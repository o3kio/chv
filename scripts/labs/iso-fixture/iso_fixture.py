#!/usr/bin/env python3
"""Deterministic offline #1213 bootable ISO fixture builder and validator.

This module builds a small synthetic ISO9660/El Torito hybrid image in pure
Python (standard library only).  It is structural preparation for the #1213
valid-ISO-fixture gap: structural validity is *not* proof that firmware will
enumerate or execute the fixture.  Live boot proof must be captured separately
in an isolated lab slot.

Layout (2048-byte ISO logical blocks, 512-byte GPT logical blocks):

  * 512-byte LBA 0: protective MBR (single 0xEE entry covering LBA 1..end)
  * 512-byte LBA 1: primary GPT header
  * 512-byte LBA 2..33: primary GPT partition entry array (128 x 128 bytes)
  * 512-byte LBA 128..383: GPT EFI System Partition (ISO block 32..95)
  * ISO block 16..18: PVD, El Torito boot record, descriptor terminator
  * ISO block 19..20: Type-L / Type-M path tables
  * ISO block 21: root directory (MARKER.TXT, EFI.IMG, BOOT.CAT)
  * ISO block 22: El Torito boot catalog (EFI platform, no-emulation)
  * ISO block 32..95: ESP FAT12 image containing /EFI/BOOT/BOOTX64.EFI
  * 512-byte LBA 479..510: backup GPT partition entry array
  * 512-byte LBA 511: backup GPT header

The EFI payload is a minimal PE32+ UEFI application (x86_64) that prints a
distinct marker to UEFI ConOut and COM1, then halts in an infinite loop.  The
ISO also carries /MARKER.TXT with a separate marker string.  Both markers are
deterministic and parameterizable for tests.

No code here mounts an image, opens /dev/kvm, launches firmware, or executes a
VM/ISO.  Host tools such as xorriso/sgdisk are never required.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
import zlib
from pathlib import Path

SECTOR_SIZE = 2048
GPT_SECTOR_SIZE = 512

DEFAULT_PAYLOAD_MARKER = "CHV-ISO-FIXTURE-PAYLOAD-BOOTED-1213"
DEFAULT_ISO_MARKER = "CHV-ISO-FIXTURE-MARKER-1213-PRESENT"
MAX_MARKER_LENGTH = 256
DEFAULT_TIMESTAMP = (2026, 12, 30, 0, 0, 0)

TOTAL_ISO_SECTORS = 128
ESP_ISO_LBA = 32
ESP_SECTOR_COUNT = 256  # 512-byte sectors => 128 KiB
ESP_SIZE = ESP_SECTOR_COUNT * GPT_SECTOR_SIZE
ESP_START_LBA = ESP_ISO_LBA * (SECTOR_SIZE // GPT_SECTOR_SIZE)
ESP_LAST_LBA = ESP_START_LBA + ESP_SECTOR_COUNT - 1

PVD_LBA = 16
BOOT_RECORD_LBA = 17
TERMINATOR_LBA = 18
PATH_TABLE_L_LBA = 19
PATH_TABLE_M_LBA = 20
ROOT_DIR_LBA = 21
BOOT_CATALOG_LBA = 22
MARKER_FILE_LBA = 23

GPT_ENTRY_COUNT = 128
GPT_ENTRY_SIZE = 128
GPT_ENTRY_ARRAY_SECTORS = (GPT_ENTRY_COUNT * GPT_ENTRY_SIZE) // GPT_SECTOR_SIZE
GPT_PRIMARY_ENTRY_LBA = 2
GPT_FIRST_USABLE_LBA = GPT_PRIMARY_ENTRY_LBA + GPT_ENTRY_ARRAY_SECTORS
GPT_TOTAL_LBA = TOTAL_ISO_SECTORS * (SECTOR_SIZE // GPT_SECTOR_SIZE)
GPT_BACKUP_HEADER_LBA = GPT_TOTAL_LBA - 1
GPT_BACKUP_ENTRY_LBA = GPT_BACKUP_HEADER_LBA - GPT_ENTRY_ARRAY_SECTORS
GPT_LAST_USABLE_LBA = GPT_BACKUP_ENTRY_LBA - 1

ESP_TYPE_GUID = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
DISK_GUID = "12130000-0000-4000-8000-000000000001"
ESP_PARTITION_GUID = "12130000-0000-4000-8000-000000000002"

FAT_TOTAL_SECTORS = 256
FAT_RESERVED_SECTORS = 1
FAT_NUM_FATS = 2
FAT_ROOT_ENTRIES = 32
FAT_ROOT_DIR_SECTORS = (FAT_ROOT_ENTRIES * 32 + 511) // 512
FAT_SECTORS_PER_FAT = 1
FAT_DATA_START_SECTOR = (
    FAT_RESERVED_SECTORS + FAT_NUM_FATS * FAT_SECTORS_PER_FAT + FAT_ROOT_DIR_SECTORS
)
FAT_CLUSTER_COUNT = FAT_TOTAL_SECTORS - FAT_DATA_START_SECTOR
FAT_DATE = ((2026 - 1980) << 9) | (12 << 5) | 30


def both16(value: int) -> bytes:
    return struct.pack("<H", value) + struct.pack(">H", value)


def both32(value: int) -> bytes:
    return struct.pack("<I", value) + struct.pack(">I", value)


def guid_bytes(text: str) -> bytes:
    parts = text.split("-")
    if len(parts) != 5:
        raise ValueError(f"invalid GUID: {text}")
    return (
        bytes.fromhex(parts[0])[::-1]
        + bytes.fromhex(parts[1])[::-1]
        + bytes.fromhex(parts[2])[::-1]
        + bytes.fromhex(parts[3])
        + bytes.fromhex(parts[4])
    )


def _crc32(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def _iso_date(timestamp: tuple[int, int, int, int, int, int]) -> bytes:
    year, month, day, hour, minute, second = timestamp
    return bytes([(year - 1900) & 0xFF, month, day, hour, minute, second, 0])


def _iso_datetime_strings(timestamp: tuple[int, int, int, int, int, int]) -> bytes:
    year, month, day, hour, minute, second = timestamp
    return (
        f"{year:04d}{month:02d}{day:02d}{hour:02d}{minute:02d}{second:02d}"
        "00"
    ).encode("ascii") + b"\x00"


def _iso_dir_record(
    name: bytes,
    extent: int,
    size: int,
    flags: int,
    timestamp: tuple[int, int, int, int, int, int],
) -> bytes:
    record = bytearray(33)
    record[0] = 0  # length, filled below
    record[1] = 0  # extended attribute record length
    record[2:10] = both32(extent)
    record[10:18] = both32(size)
    record[18:25] = _iso_date(timestamp)
    record[25] = flags
    record[26] = 0  # file unit size
    record[27] = 0  # interleave gap size
    record[28:32] = both16(1)  # volume sequence number
    record[32] = len(name)
    record.extend(name)
    if len(record) % 2:
        record.append(0)
    record[0] = len(record)
    return bytes(record)


def _fat12_set_entry(fat: bytearray, index: int, value: int) -> None:
    offset = index + index // 2
    value &= 0xFFF
    if index % 2 == 0:
        fat[offset] = value & 0xFF
        fat[offset + 1] = (fat[offset + 1] & 0xF0) | ((value >> 8) & 0x0F)
    else:
        fat[offset] = (fat[offset] & 0x0F) | ((value & 0x0F) << 4)
        fat[offset + 1] = (value >> 4) & 0xFF


def _fat_dir_entry(name: bytes, attr: int, cluster: int, size: int) -> bytes:
    if len(name) != 11:
        raise ValueError(f"FAT name must be 11 bytes: {name!r}")
    entry = bytearray(32)
    entry[0:11] = name
    entry[11] = attr
    entry[12] = 0
    entry[13] = 0
    entry[14:16] = struct.pack("<H", 0)  # creation time 00:00:00
    entry[16:18] = struct.pack("<H", FAT_DATE)
    entry[18:20] = struct.pack("<H", FAT_DATE)
    entry[20:22] = struct.pack("<H", cluster >> 16)
    entry[22:24] = struct.pack("<H", 0)  # write time
    entry[24:26] = struct.pack("<H", FAT_DATE)
    entry[26:28] = struct.pack("<H", cluster & 0xFFFF)
    entry[28:32] = struct.pack("<I", size)
    return bytes(entry)


def _assemble_efi_code(payload_marker: str) -> bytes:
    utf16 = payload_marker.encode("utf-16le") + "\r\n".encode("utf-16le") + b"\x00\x00"
    ascii_text = payload_marker.encode("ascii") + b"\r\n\x00"

    code = bytearray()
    # ConOut = SystemTable->ConOut (RDX + 0x40), then ConOut->OutputString.
    code += bytes.fromhex("48 8B 42 40")  # mov rax, [rdx+0x40]
    code += bytes.fromhex("48 89 C1")  # mov rcx, rax
    code += bytes.fromhex("48 8B 41 08")  # mov rax, [rcx+0x08]
    code += bytes.fromhex("48 8D 15")  # lea rdx, [rip+disp32]
    lea_conout_disp = len(code)
    code += b"\x00\x00\x00\x00"
    code += bytes.fromhex("48 83 EC 28")  # sub rsp, 0x28
    code += bytes.fromhex("FF D0")  # call rax
    code += bytes.fromhex("48 83 C4 28")  # add rsp, 0x28

    # Write ASCII marker to COM1 (0x3F8) with LSR polling.
    code += bytes.fromhex("4C 8D 15")  # lea r10, [rip+disp32]
    lea_serial_disp = len(code)
    code += b"\x00\x00\x00\x00"
    loop_off = len(code)
    code += bytes.fromhex("66 BA FD 03")  # mov dx, 0x3FD
    wait_off = len(code)
    code += bytes.fromhex("EC A8 20")  # in al, dx; test al, 0x20
    jz_wait_off = len(code)
    code += b"\x74\x00"
    code += bytes.fromhex("66 BA F8 03")  # mov dx, 0x3F8
    code += bytes.fromhex("41 8A 02")  # mov al, [r10]
    code += bytes.fromhex("84 C0")  # test al, al
    jz_done_off = len(code)
    code += b"\x74\x00"
    code += bytes.fromhex("EE")  # out dx, al
    code += bytes.fromhex("49 FF C2")  # inc r10
    jmp_loop_off = len(code)
    code += b"\xEB\x00"
    done_off = len(code)
    code += bytes.fromhex("EB FE")  # jmp $ (do not fall through to OS disk)

    utf16_off = len(code)
    code += utf16
    ascii_off = len(code)
    code += ascii_text

    def rel8(target: int, instruction_end: int) -> int:
        delta = target - instruction_end
        if not -128 <= delta <= 127:
            raise ValueError("relative branch out of range")
        return delta & 0xFF

    code[jz_wait_off + 1] = rel8(wait_off, jz_wait_off + 2)
    code[jz_done_off + 1] = rel8(done_off, jz_done_off + 2)
    code[jmp_loop_off + 1] = rel8(loop_off, jmp_loop_off + 2)
    struct.pack_into("<i", code, lea_conout_disp, utf16_off - (lea_conout_disp + 4))
    struct.pack_into("<i", code, lea_serial_disp, ascii_off - (lea_serial_disp + 4))
    return bytes(code)


def build_efi_payload(payload_marker: str = DEFAULT_PAYLOAD_MARKER) -> bytes:
    """Build a deterministic minimal PE32+ x86_64 UEFI application."""
    code = _assemble_efi_code(payload_marker)
    text_raw_size = ((len(code) + 511) // 512) * 512
    reloc = struct.pack("<II", 0x1000, 12) + struct.pack("<H", 0) + b"\x00\x00"
    reloc_raw_size = 512
    size_of_image = 0x3000
    reloc_rva = 0x2000
    headers_size = 0x200

    image = bytearray(headers_size + text_raw_size + reloc_raw_size)
    # DOS header
    image[0:2] = b"MZ"
    struct.pack_into("<I", image, 0x3C, 0x80)

    # PE signature + COFF header
    image[0x80:0x84] = b"PE\x00\x00"
    coff = 0x84
    struct.pack_into("<H", image, coff + 0, 0x8664)  # AMD64
    struct.pack_into("<H", image, coff + 2, 2)  # sections
    struct.pack_into("<I", image, coff + 4, 0)
    struct.pack_into("<I", image, coff + 8, 0)
    struct.pack_into("<I", image, coff + 12, 0)
    struct.pack_into("<H", image, coff + 16, 0xF0)  # optional header size
    struct.pack_into("<H", image, coff + 18, 0x0222)

    opt = 0x98
    struct.pack_into("<H", image, opt + 0, 0x20B)  # PE32+
    image[opt + 2] = 1
    struct.pack_into("<I", image, opt + 4, text_raw_size)  # SizeOfCode
    struct.pack_into("<I", image, opt + 8, reloc_raw_size)
    struct.pack_into("<I", image, opt + 16, 0x1000)  # AddressOfEntryPoint
    struct.pack_into("<I", image, opt + 20, 0x1000)  # BaseOfCode
    struct.pack_into("<Q", image, opt + 24, 0x140000000)  # ImageBase
    struct.pack_into("<I", image, opt + 32, 0x1000)  # SectionAlignment
    struct.pack_into("<I", image, opt + 36, 0x200)  # FileAlignment
    struct.pack_into("<H", image, opt + 40, 0)  # OS version
    struct.pack_into("<H", image, opt + 48, 0)  # Subsystem version
    struct.pack_into("<I", image, opt + 56, size_of_image)
    struct.pack_into("<I", image, opt + 60, headers_size)
    struct.pack_into("<H", image, opt + 68, 10)  # EFI application
    struct.pack_into("<I", image, opt + 108, 16)  # NumberOfRvaAndSizes
    # DataDirectory[5] = Base Relocation Table
    struct.pack_into("<II", image, opt + 112 + 5 * 8, reloc_rva, len(reloc))

    sect = opt + 0xF0
    image[sect : sect + 8] = b".text\x00\x00\x00"
    struct.pack_into("<IIII", image, sect + 8, len(code), 0x1000, text_raw_size, headers_size)
    struct.pack_into("<I", image, sect + 36, 0x60000020)
    sect2 = sect + 40
    image[sect2 : sect2 + 8] = b".reloc\x00\x00"
    struct.pack_into(
        "<IIII", image, sect2 + 8, len(reloc), reloc_rva, reloc_raw_size, headers_size + text_raw_size
    )
    struct.pack_into("<I", image, sect2 + 36, 0x42000040)

    image[headers_size : headers_size + len(code)] = code
    reloc_off = headers_size + text_raw_size
    image[reloc_off : reloc_off + len(reloc)] = reloc
    return bytes(image)


def build_esp_image(payload_marker: str = DEFAULT_PAYLOAD_MARKER) -> bytes:
    """Build a deterministic FAT12 EFI System Partition image."""
    pe = build_efi_payload(payload_marker)
    pe_clusters = (len(pe) + 511) // 512
    efi_dir_cluster = 2
    boot_dir_cluster = 3
    pe_first_cluster = 4
    last_cluster = pe_first_cluster + pe_clusters - 1
    if last_cluster + 1 > FAT_CLUSTER_COUNT + 1:
        raise ValueError("EFI payload does not fit in FAT12 fixture")

    image = bytearray(ESP_SIZE)
    bpb = image
    bpb[0:3] = bytes.fromhex("EB 3C 90")
    bpb[3:11] = b"MSWIN4.1"
    struct.pack_into("<H", bpb, 11, 512)
    bpb[13] = 1
    struct.pack_into("<H", bpb, 14, FAT_RESERVED_SECTORS)
    bpb[16] = FAT_NUM_FATS
    struct.pack_into("<H", bpb, 17, FAT_ROOT_ENTRIES)
    struct.pack_into("<H", bpb, 19, FAT_TOTAL_SECTORS)
    bpb[21] = 0xF8
    struct.pack_into("<H", bpb, 22, FAT_SECTORS_PER_FAT)
    struct.pack_into("<H", bpb, 24, 63)
    struct.pack_into("<H", bpb, 26, 255)
    struct.pack_into("<I", bpb, 28, 0)
    struct.pack_into("<I", bpb, 32, FAT_TOTAL_SECTORS)
    bpb[36] = 0x80
    bpb[38] = 0x29
    struct.pack_into("<I", bpb, 39, 0x12132026)
    bpb[43:54] = b"CHV_ISO1213"
    bpb[54:62] = b"FAT12   "
    bpb[510:512] = b"\x55\xAA"

    fat = bytearray(FAT_SECTORS_PER_FAT * 512)
    _fat12_set_entry(fat, 0, 0xFF8)
    _fat12_set_entry(fat, 1, 0xFFF)
    _fat12_set_entry(fat, efi_dir_cluster, 0xFFF)
    _fat12_set_entry(fat, boot_dir_cluster, 0xFFF)
    for index in range(pe_first_cluster, last_cluster):
        _fat12_set_entry(fat, index, index + 1)
    _fat12_set_entry(fat, last_cluster, 0xFFF)
    fat1_off = FAT_RESERVED_SECTORS * 512
    image[fat1_off : fat1_off + len(fat)] = fat
    fat2_off = (FAT_RESERVED_SECTORS + FAT_SECTORS_PER_FAT) * 512
    image[fat2_off : fat2_off + len(fat)] = fat

    root_off = (FAT_RESERVED_SECTORS + FAT_NUM_FATS * FAT_SECTORS_PER_FAT) * 512
    root_entries = [
        _fat_dir_entry(b"CHV_ISO1213", 0x08, 0, 0),
        _fat_dir_entry(b"EFI        ", 0x10, efi_dir_cluster, 0),
    ]
    root_bytes = b"".join(root_entries)
    image[root_off : root_off + len(root_bytes)] = root_bytes

    def cluster_offset(cluster: int) -> int:
        return FAT_DATA_START_SECTOR * 512 + (cluster - 2) * 512

    efi_entries = b"".join(
        [
            _fat_dir_entry(b".          ", 0x10, efi_dir_cluster, 0),
            _fat_dir_entry(b"..         ", 0x10, 0, 0),
            _fat_dir_entry(b"BOOT       ", 0x10, boot_dir_cluster, 0),
        ]
    )
    efi_off = cluster_offset(efi_dir_cluster)
    image[efi_off : efi_off + len(efi_entries)] = efi_entries

    boot_entries = b"".join(
        [
            _fat_dir_entry(b".          ", 0x10, boot_dir_cluster, 0),
            _fat_dir_entry(b"..         ", 0x10, efi_dir_cluster, 0),
            _fat_dir_entry(b"BOOTX64 EFI", 0x20, pe_first_cluster, len(pe)),
        ]
    )
    boot_off = cluster_offset(boot_dir_cluster)
    image[boot_off : boot_off + len(boot_entries)] = boot_entries

    pe_off = cluster_offset(pe_first_cluster)
    image[pe_off : pe_off + len(pe)] = pe
    return bytes(image)


def _gpt_header(
    *,
    current_lba: int,
    backup_lba: int,
    entry_lba: int,
    entry_array_crc: int,
) -> bytes:
    header = bytearray(512)
    header[0:8] = b"EFI PART"
    struct.pack_into("<I", header, 8, 0x00010000)
    struct.pack_into("<I", header, 12, 92)
    struct.pack_into("<I", header, 16, 0)  # header CRC placeholder
    struct.pack_into("<I", header, 20, 0)
    struct.pack_into("<Q", header, 24, current_lba)
    struct.pack_into("<Q", header, 32, backup_lba)
    struct.pack_into("<Q", header, 40, GPT_FIRST_USABLE_LBA)
    struct.pack_into("<Q", header, 48, GPT_LAST_USABLE_LBA)
    header[56:72] = guid_bytes(DISK_GUID)
    struct.pack_into("<Q", header, 72, entry_lba)
    struct.pack_into("<I", header, 80, GPT_ENTRY_COUNT)
    struct.pack_into("<I", header, 84, GPT_ENTRY_SIZE)
    struct.pack_into("<I", header, 88, entry_array_crc)
    struct.pack_into("<I", header, 16, _crc32(bytes(header[:92])))
    return bytes(header)


def build_gpt_entries() -> bytes:
    entries = bytearray(GPT_ENTRY_COUNT * GPT_ENTRY_SIZE)
    entry = entries[0:GPT_ENTRY_SIZE]
    entry[0:16] = guid_bytes(ESP_TYPE_GUID)
    entry[16:32] = guid_bytes(ESP_PARTITION_GUID)
    struct.pack_into("<Q", entry, 32, ESP_START_LBA)
    struct.pack_into("<Q", entry, 40, ESP_LAST_LBA)
    struct.pack_into("<Q", entry, 48, 0)
    name = "CHV ISO1213 ESP".encode("utf-16le")
    entry[56 : 56 + len(name)] = name
    entries[0:GPT_ENTRY_SIZE] = entry
    return bytes(entries)


def _protective_mbr() -> bytes:
    mbr = bytearray(512)
    # Partition table entry 0: protective 0xEE, LBA 1..end.
    entry = 446
    mbr[entry + 0] = 0x00
    mbr[entry + 1 : entry + 4] = b"\x00\x02\x00"
    mbr[entry + 4] = 0xEE
    mbr[entry + 5 : entry + 8] = b"\xFF\xFF\xFF"
    struct.pack_into("<I", mbr, entry + 8, 1)
    struct.pack_into("<I", mbr, entry + 12, min(GPT_TOTAL_LBA - 1, 0xFFFFFFFF))
    mbr[510:512] = b"\x55\xAA"
    return bytes(mbr)


def build_fixture(
    *,
    payload_marker: str = DEFAULT_PAYLOAD_MARKER,
    iso_marker: str = DEFAULT_ISO_MARKER,
    timestamp: tuple[int, int, int, int, int, int] = DEFAULT_TIMESTAMP,
) -> bytes:
    """Build a deterministic structural ISO9660/El Torito/GPT fixture."""
    if (
        not isinstance(payload_marker, str)
        or not payload_marker
        or not payload_marker.isascii()
        or len(payload_marker) > MAX_MARKER_LENGTH
    ):
        raise ValueError(
            f"payload marker must be non-empty ASCII of at most {MAX_MARKER_LENGTH} bytes"
        )
    if (
        not isinstance(iso_marker, str)
        or not iso_marker
        or not iso_marker.isascii()
        or len(iso_marker) > MAX_MARKER_LENGTH
    ):
        raise ValueError(
            f"iso marker must be non-empty ASCII of at most {MAX_MARKER_LENGTH} bytes"
        )

    esp = build_esp_image(payload_marker)
    marker_content = (iso_marker + "\n").encode("ascii")
    image = bytearray(TOTAL_ISO_SECTORS * SECTOR_SIZE)

    def write_block(lba: int, data: bytes) -> None:
        offset = lba * SECTOR_SIZE
        if offset + len(data) > len(image):
            raise ValueError(f"write beyond image at ISO LBA {lba}")
        image[offset : offset + len(data)] = data

    # System area: protective MBR + primary GPT metadata.
    image[0:512] = _protective_mbr()
    entries = build_gpt_entries()
    entries_crc = _crc32(entries)
    image[512:1024] = _gpt_header(
        current_lba=1,
        backup_lba=GPT_BACKUP_HEADER_LBA,
        entry_lba=GPT_PRIMARY_ENTRY_LBA,
        entry_array_crc=entries_crc,
    )
    image[GPT_PRIMARY_ENTRY_LBA * 512 : GPT_PRIMARY_ENTRY_LBA * 512 + len(entries)] = entries

    # Backup GPT metadata at the end of the image.
    image[GPT_BACKUP_ENTRY_LBA * 512 : GPT_BACKUP_ENTRY_LBA * 512 + len(entries)] = entries
    image[GPT_BACKUP_HEADER_LBA * 512 : GPT_BACKUP_HEADER_LBA * 512 + 512] = _gpt_header(
        current_lba=GPT_BACKUP_HEADER_LBA,
        backup_lba=1,
        entry_lba=GPT_BACKUP_ENTRY_LBA,
        entry_array_crc=entries_crc,
    )

    # ISO9660 primary volume descriptor.
    pvd = bytearray(SECTOR_SIZE)
    pvd[0] = 1
    pvd[1:6] = b"CD001"
    pvd[6] = 1
    pvd[8:40] = b" " * 32
    pvd[40:72] = b"CHV_ISO_FIXTURE_1213".ljust(32, b" ")
    pvd[80:88] = both32(TOTAL_ISO_SECTORS)
    pvd[120:124] = both16(1)
    pvd[124:128] = both16(1)
    pvd[128:132] = both16(SECTOR_SIZE)
    path_table_size = 10
    pvd[132:140] = both32(path_table_size)
    pvd[140:144] = struct.pack("<I", PATH_TABLE_L_LBA)
    pvd[148:152] = struct.pack(">I", PATH_TABLE_M_LBA)
    root_record = _iso_dir_record(b"\x00", ROOT_DIR_LBA, SECTOR_SIZE, 2, timestamp)
    pvd[156:190] = root_record
    pvd[190:318] = b" " * 128
    pvd[318:446] = b" " * 128
    pvd[446:574] = b" " * 128
    pvd[574:702] = b"CHV ISO FIXTURE BUILDER".ljust(128, b" ")
    pvd[702:739] = b" " * 37
    pvd[739:776] = b" " * 37
    pvd[776:813] = b" " * 37
    pvd[813:830] = _iso_datetime_strings(timestamp)
    pvd[830:847] = _iso_datetime_strings(timestamp)
    pvd[847:864] = b"0" * 16 + b"\x00"
    pvd[864:881] = b"0" * 16 + b"\x00"
    pvd[881] = 1
    write_block(PVD_LBA, bytes(pvd))

    # El Torito boot record volume descriptor.
    boot_record = bytearray(SECTOR_SIZE)
    boot_record[0] = 0
    boot_record[1:6] = b"CD001"
    boot_record[6] = 1
    boot_record[7:39] = b"EL TORITO SPECIFICATION".ljust(32, b"\x00")
    struct.pack_into("<I", boot_record, 71, BOOT_CATALOG_LBA)
    write_block(BOOT_RECORD_LBA, bytes(boot_record))

    terminator = bytearray(SECTOR_SIZE)
    terminator[0] = 255
    terminator[1:6] = b"CD001"
    terminator[6] = 1
    write_block(TERMINATOR_LBA, bytes(terminator))

    # Path tables (root only).
    path_l = bytes([1, 0]) + struct.pack("<I", ROOT_DIR_LBA) + struct.pack("<H", 1) + b"\x00\x00"
    path_m = bytes([1, 0]) + struct.pack(">I", ROOT_DIR_LBA) + struct.pack(">H", 1) + b"\x00\x00"
    write_block(PATH_TABLE_L_LBA, path_l)
    write_block(PATH_TABLE_M_LBA, path_m)

    # Root directory entries.
    root_dir = bytearray()
    root_dir += _iso_dir_record(b"\x00", ROOT_DIR_LBA, SECTOR_SIZE, 2, timestamp)
    root_dir += _iso_dir_record(b"\x01", ROOT_DIR_LBA, SECTOR_SIZE, 2, timestamp)
    root_dir += _iso_dir_record(b"BOOT.CAT;1", BOOT_CATALOG_LBA, 64, 0, timestamp)
    root_dir += _iso_dir_record(b"EFI.IMG;1", ESP_ISO_LBA, ESP_SIZE, 0, timestamp)
    root_dir += _iso_dir_record(b"MARKER.TXT;1", MARKER_FILE_LBA, len(marker_content), 0, timestamp)
    if len(root_dir) > SECTOR_SIZE:
        raise ValueError("root directory exceeds one sector")
    write_block(ROOT_DIR_LBA, bytes(root_dir))

    # El Torito boot catalog (EFI platform, no-emulation, bootable entry).
    catalog = bytearray(64)
    validation = bytearray(32)
    validation[0] = 0x01
    validation[1] = 0xEF
    validation[4:28] = b"CHV ISO FIXTURE 1213".ljust(24, b"\x00")
    validation[30] = 0x55
    validation[31] = 0xAA
    word_sum = sum(struct.unpack("<16H", bytes(validation))) & 0xFFFF
    checksum = (-word_sum) & 0xFFFF
    struct.pack_into("<H", validation, 28, checksum)
    initial = bytearray(32)
    initial[0] = 0x88
    initial[1] = 0x00
    struct.pack_into("<H", initial, 6, ESP_SECTOR_COUNT)
    struct.pack_into("<I", initial, 8, ESP_ISO_LBA)
    catalog[0:32] = validation
    catalog[32:64] = initial
    write_block(BOOT_CATALOG_LBA, bytes(catalog))

    write_block(MARKER_FILE_LBA, marker_content)
    write_block(ESP_ISO_LBA, esp)
    return bytes(image)


def fixture_manifest(
    data: bytes,
    builder_path: Path | None = None,
    *,
    payload_marker: str = DEFAULT_PAYLOAD_MARKER,
    iso_marker: str = DEFAULT_ISO_MARKER,
) -> dict:
    pvd = data[PVD_LBA * SECTOR_SIZE : (PVD_LBA + 1) * SECTOR_SIZE]
    root_record = pvd[156:190] if len(pvd) >= 190 else b""
    return {
        "schema": "chv-iso-fixture-v1",
        "structural_only": True,
        "live_boot_proof": "not_run",
        "size_bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "iso_logical_block_size": SECTOR_SIZE,
        "iso_logical_blocks": len(data) // SECTOR_SIZE,
        "gpt_logical_block_size": GPT_SECTOR_SIZE,
        "gpt_total_lba": len(data) // GPT_SECTOR_SIZE,
        "gpt_first_usable_lba": GPT_FIRST_USABLE_LBA,
        "gpt_last_usable_lba": GPT_LAST_USABLE_LBA,
        "gpt_esp_first_lba": ESP_START_LBA,
        "gpt_esp_last_lba": ESP_LAST_LBA,
        "gpt_disk_guid": DISK_GUID,
        "gpt_partition_guid": ESP_PARTITION_GUID,
        "el_torito_catalog_lba": BOOT_CATALOG_LBA,
        "el_torito_platform": "efi",
        "el_torito_load_rba": ESP_ISO_LBA,
        "el_torito_sector_count": ESP_SECTOR_COUNT,
        "iso_root_record_len": root_record[0] if root_record else 0,
        "iso_marker": iso_marker,
        "payload_marker": payload_marker,
        "builder_sha256": (
            hashlib.sha256(builder_path.read_bytes()).hexdigest()
            if builder_path is not None and builder_path.exists()
            else None
        ),
        "provenance_instructions": (
            "Record this manifest sha256 together with the fixture sha256, builder "
            "script sha256/git commit, build command, and later the firmware hash, "
            "Cloud Hypervisor binary hash, host kernel, and raw serial boot logs. "
            "Do not commit generated ISO binaries to the repository."
        ),
    }


class ValidationResult:
    def __init__(self) -> None:
        self.errors: list[dict[str, str]] = []
        self.report: dict = {
            "structural_only": True,
            "live_boot_proof": "not_run",
            "checks": [],
        }

    def error(self, code: str, message: str) -> None:
        self.errors.append({"code": code, "message": message})

    def check(self, name: str, detail: str) -> None:
        self.report["checks"].append({"name": name, "detail": detail})

    @property
    def ok(self) -> bool:
        return not self.errors

    def error_codes(self) -> set[str]:
        return {item["code"] for item in self.errors}


def _checked(data: bytes, offset: int, size: int, result: ValidationResult, code: str) -> bool:
    if offset < 0 or size < 0 or offset + size > len(data):
        result.error(code, f"range {offset}+{size} exceeds image size {len(data)}")
        return False
    return True


def _pad_guid_bytes_zero(raw: bytes) -> bool:
    return not any(raw)


def _validate_mbr(data: bytes, result: ValidationResult, total_lba: int) -> list[dict]:
    if not _checked(data, 0, 512, result, "MBR_TRUNCATED"):
        return []
    mbr = data[:512]
    if mbr[510:512] != b"\x55\xAA":
        result.error("MBR_SIGNATURE", "missing 0x55AA MBR signature")
    entries: list[dict] = []
    for index in range(4):
        off = 446 + index * 16
        status = mbr[off]
        ptype = mbr[off + 4]
        start = struct.unpack_from("<I", mbr, off + 8)[0]
        count = struct.unpack_from("<I", mbr, off + 12)[0]
        if ptype == 0 and start == 0 and count == 0:
            continue
        entry = {
            "index": index + 1,
            "status": status,
            "type": ptype,
            "start_lba": start,
            "sector_count": count,
        }
        entries.append(entry)
        if status not in (0x00, 0x80):
            result.error("MBR_STATUS", f"partition {index + 1} has invalid status 0x{status:02x}")
        if count == 0:
            result.error("MBR_PARTITION_SIZE", f"partition {index + 1} has zero size")
            continue
        if ptype == 0xEE:
            expected = min(total_lba - 1, 0xFFFFFFFF)
            if start != 1 or count != expected:
                result.error(
                    "MBR_PROTECTIVE",
                    f"protective partition must start at LBA 1 and cover {expected} "
                    f"sectors, got start={start} count={count}",
                )
        elif start + count > total_lba:
            result.error(
                "MBR_PARTITION_BOUNDS",
                f"partition {index + 1} exceeds image end ({start}+{count}>{total_lba})",
            )
    for i, first in enumerate(entries):
        first_end = first["start_lba"] + first["sector_count"]
        for second in entries[i + 1 :]:
            second_end = second["start_lba"] + second["sector_count"]
            if first["start_lba"] < second_end and second["start_lba"] < first_end:
                result.error(
                    "MBR_PARTITION_OVERLAP",
                    f"MBR partitions {first['index']} and {second['index']} overlap "
                    f"[{first['start_lba']},{first_end}) vs "
                    f"[{second['start_lba']},{second_end})",
                )
    result.report["mbr_entries"] = entries
    return entries


def _parse_gpt_header(
    data: bytes,
    lba: int,
    result: ValidationResult,
    label: str,
) -> dict | None:
    offset = lba * GPT_SECTOR_SIZE
    if not _checked(data, offset, GPT_SECTOR_SIZE, result, "GPT_TRUNCATED"):
        return None
    raw = data[offset : offset + GPT_SECTOR_SIZE]
    if raw[0:8] != b"EFI PART":
        result.error("GPT_SIGNATURE", f"{label} GPT signature missing at LBA {lba}")
        return None
    revision = struct.unpack_from("<I", raw, 8)[0]
    header_size = struct.unpack_from("<I", raw, 12)[0]
    stored_crc = struct.unpack_from("<I", raw, 16)[0]
    if revision != 0x00010000:
        result.error("GPT_REVISION", f"{label} GPT revision 0x{revision:08x} is not 1.0")
    if header_size < 92 or header_size > GPT_SECTOR_SIZE:
        result.error("GPT_HEADER_SIZE", f"{label} GPT header size {header_size} invalid")
        return None
    header_copy = bytearray(raw[:header_size])
    header_copy[16:20] = b"\x00\x00\x00\x00"
    actual_crc = _crc32(bytes(header_copy))
    if actual_crc != stored_crc:
        result.error(
            "GPT_HEADER_CRC",
            f"{label} GPT header CRC mismatch: stored 0x{stored_crc:08x} "
            f"actual 0x{actual_crc:08x}",
        )
    return {
        "current_lba": struct.unpack_from("<Q", raw, 24)[0],
        "backup_lba": struct.unpack_from("<Q", raw, 32)[0],
        "first_usable_lba": struct.unpack_from("<Q", raw, 40)[0],
        "last_usable_lba": struct.unpack_from("<Q", raw, 48)[0],
        "disk_guid": raw[56:72],
        "entry_lba": struct.unpack_from("<Q", raw, 72)[0],
        "entry_count": struct.unpack_from("<I", raw, 80)[0],
        "entry_size": struct.unpack_from("<I", raw, 84)[0],
        "entry_array_crc": struct.unpack_from("<I", raw, 88)[0],
    }


def _validate_gpt(
    data: bytes,
    result: ValidationResult,
    total_lba: int,
    mbr_entries: list[dict],
) -> dict | None:
    if total_lba < 68:
        result.error("GPT_TOO_SMALL", "image too small for primary/backup GPT")
        return None
    primary = _parse_gpt_header(data, 1, result, "primary")
    if primary is None:
        return None
    if primary["current_lba"] != 1:
        result.error(
            "GPT_PRIMARY_LOCATION",
            f"primary GPT current LBA must be 1, got {primary['current_lba']}",
        )
    if primary["backup_lba"] != total_lba - 1:
        result.error(
            "GPT_BACKUP_LOCATION",
            f"primary GPT backup LBA must be {total_lba - 1}, got {primary['backup_lba']}",
        )
    entry_count = primary["entry_count"]
    entry_size = primary["entry_size"]
    if entry_count == 0 or entry_size < 128 or entry_size % 8 != 0:
        result.error(
            "GPT_ENTRY_LAYOUT",
            f"invalid GPT entry count/size {entry_count}/{entry_size}",
        )
        return None
    array_bytes = entry_count * entry_size
    array_sectors = (array_bytes + GPT_SECTOR_SIZE - 1) // GPT_SECTOR_SIZE
    entry_lba = primary["entry_lba"]
    backup_lba = primary["backup_lba"]
    backup_entry_lba = backup_lba - array_sectors
    if entry_lba < 2:
        result.error("GPT_ENTRY_LOCATION", f"primary entry array at invalid LBA {entry_lba}")
    if not _checked(
        data,
        entry_lba * GPT_SECTOR_SIZE,
        array_bytes,
        result,
        "GPT_ENTRY_TRUNCATED",
    ):
        return None
    entries_raw = data[
        entry_lba * GPT_SECTOR_SIZE : entry_lba * GPT_SECTOR_SIZE + array_bytes
    ]
    entries_crc = _crc32(entries_raw)
    if entries_crc != primary["entry_array_crc"]:
        result.error(
            "GPT_ENTRY_CRC",
            f"primary GPT entry array CRC mismatch: stored "
            f"0x{primary['entry_array_crc']:08x} actual 0x{entries_crc:08x}",
        )
    first_usable = primary["first_usable_lba"]
    last_usable = primary["last_usable_lba"]
    actual_first_usable = entry_lba + array_sectors
    actual_backup_entry_lba = backup_lba - array_sectors
    if first_usable < actual_first_usable:
        result.error(
            "GPT_FIRST_USABLE",
            f"first usable LBA {first_usable} overlaps primary metadata ending at "
            f"{actual_first_usable - 1}",
        )
    if last_usable >= actual_backup_entry_lba:
        result.error(
            "GPT_LAST_USABLE",
            f"last usable LBA {last_usable} overlaps backup metadata starting at "
            f"{actual_backup_entry_lba}",
        )
    if last_usable < first_usable:
        result.error("GPT_USABLE_RANGE", "last usable LBA precedes first usable LBA")

    partitions: list[dict] = []
    for index in range(entry_count):
        raw_entry = entries_raw[index * entry_size : (index + 1) * entry_size]
        type_guid = raw_entry[0:16]
        if _pad_guid_bytes_zero(type_guid):
            continue
        first = struct.unpack_from("<Q", raw_entry, 32)[0]
        last = struct.unpack_from("<Q", raw_entry, 40)[0]
        attributes = struct.unpack_from("<Q", raw_entry, 48)[0]
        name_raw = raw_entry[56:128]
        try:
            name = name_raw.decode("utf-16le").split("\x00", 1)[0]
        except UnicodeDecodeError:
            name = "<invalid utf-16le>"
        partition = {
            "index": index,
            "type_guid": type_guid,
            "unique_guid": raw_entry[16:32],
            "first_lba": first,
            "last_lba": last,
            "attributes": attributes,
            "name": name,
        }
        partitions.append(partition)
        if last < first:
            result.error(
                "GPT_PARTITION_RANGE",
                f"partition {index} has last LBA {last} before first LBA {first}",
            )
            continue
        interval = (first, last + 1)
        primary_array_range = (entry_lba, entry_lba + array_sectors)
        backup_array_range = (actual_backup_entry_lba, backup_lba)
        if interval[0] < primary_array_range[1] and primary_array_range[0] < interval[1]:
            result.error(
                "GPT_OVERLAP_ENTRY_ARRAY",
                f"partition {index} [{first},{last}] overlaps primary GPT entry "
                f"array [{primary_array_range[0]},{primary_array_range[1] - 1}]",
            )
        if interval[0] < backup_array_range[1] and backup_array_range[0] < interval[1]:
            result.error(
                "GPT_OVERLAP_ENTRY_ARRAY",
                f"partition {index} [{first},{last}] overlaps backup GPT entry "
                f"array [{backup_array_range[0]},{backup_array_range[1] - 1}]",
            )
        if interval[0] < 2 or interval[1] > total_lba:
            result.error(
                "GPT_OVERLAP_METADATA",
                f"partition {index} [{first},{last}] overlaps GPT header/disk boundary",
            )
        if first < first_usable or last > last_usable:
            result.error(
                "GPT_PARTITION_OUT_OF_USABLE",
                f"partition {index} [{first},{last}] outside usable range "
                f"[{first_usable},{last_usable}]",
            )
    for i, first in enumerate(partitions):
        if first["last_lba"] < first["first_lba"]:
            continue
        for second in partitions[i + 1 :]:
            if second["last_lba"] < second["first_lba"]:
                continue
            if first["first_lba"] <= second["last_lba"] and second["first_lba"] <= first["last_lba"]:
                result.error(
                    "GPT_PARTITION_OVERLAP",
                    f"GPT partitions {first['index']} and {second['index']} overlap "
                    f"[{first['first_lba']},{first['last_lba']}] vs "
                    f"[{second['first_lba']},{second['last_lba']}]",
                )

    # Backup GPT header and entries must mirror the primary table.
    backup = _parse_gpt_header(data, backup_lba, result, "backup")
    if backup is not None:
        if backup["current_lba"] != backup_lba or backup["backup_lba"] != 1:
            result.error(
                "GPT_BACKUP_LOCATION",
                "backup GPT header current/alternate LBA fields are inconsistent",
            )
        if backup["entry_lba"] != backup_entry_lba:
            result.error(
                "GPT_BACKUP_ENTRY_LOCATION",
                f"backup GPT entry array LBA {backup['entry_lba']} != {backup_entry_lba}",
            )
        if backup["entry_array_crc"] != primary["entry_array_crc"]:
            result.error("GPT_BACKUP_ENTRY_CRC", "backup GPT entry CRC differs from primary")
        if (
            backup["first_usable_lba"] != primary["first_usable_lba"]
            or backup["last_usable_lba"] != primary["last_usable_lba"]
            or backup["entry_count"] != entry_count
            or backup["entry_size"] != entry_size
            or backup["disk_guid"] != primary["disk_guid"]
        ):
            result.error("GPT_BACKUP_HEADER", "backup GPT header fields differ from primary")
        if _checked(
            data,
            backup_entry_lba * GPT_SECTOR_SIZE,
            array_bytes,
            result,
            "GPT_BACKUP_TRUNCATED",
        ):
            backup_entries = data[
                backup_entry_lba * GPT_SECTOR_SIZE : backup_entry_lba * GPT_SECTOR_SIZE + array_bytes
            ]
            if backup_entries != entries_raw:
                result.error("GPT_BACKUP_ENTRY_MISMATCH", "backup GPT entry array differs from primary")
            if _crc32(backup_entries) != backup["entry_array_crc"]:
                result.error("GPT_BACKUP_ENTRY_CRC", "backup GPT entry array CRC mismatch")

    # Non-protective hybrid MBR partitions must not overlap GPT metadata either.
    for entry in mbr_entries:
        if entry["type"] == 0xEE or entry["sector_count"] == 0:
            continue
        start = entry["start_lba"]
        end = start + entry["sector_count"]
        if start < actual_first_usable or end > actual_backup_entry_lba:
            result.error(
                "MBR_OVERLAP_GPT_METADATA",
                f"MBR partition {entry['index']} overlaps GPT metadata/usable boundary",
            )

    esp_type = guid_bytes(ESP_TYPE_GUID)
    esp_partitions = [p for p in partitions if p["type_guid"] == esp_type]
    if not esp_partitions:
        result.error("GPT_ESP_MISSING", "no EFI System Partition entry in GPT")
    result.report["gpt"] = {
        "backup_lba": backup_lba,
        "first_usable_lba": first_usable,
        "last_usable_lba": last_usable,
        "entry_count": entry_count,
        "entry_size": entry_size,
        "partitions": [
            {
                "index": p["index"],
                "name": p["name"],
                "first_lba": p["first_lba"],
                "last_lba": p["last_lba"],
                "type_guid": p["type_guid"].hex(),
            }
            for p in partitions
        ],
    }
    result.check("gpt", f"{len(partitions)} non-overlapping partition(s)")
    return {"header": primary, "partitions": partitions, "esp": esp_partitions[0] if esp_partitions else None}


def _iso_dir_records(extent_bytes: bytes, result: ValidationResult, label: str) -> list[dict]:
    records: list[dict] = []
    pos = 0
    while pos < len(extent_bytes):
        length = extent_bytes[pos]
        if length == 0:
            next_sector = ((pos // SECTOR_SIZE) + 1) * SECTOR_SIZE
            if next_sector >= len(extent_bytes):
                break
            pos = next_sector
            continue
        if length < 34 or pos + length > len(extent_bytes):
            result.error("ISO_DIR_RECORD", f"{label}: invalid directory record length {length}")
            break
        raw = extent_bytes[pos : pos + length]
        name_len = raw[32]
        if 33 + name_len > length:
            result.error("ISO_DIR_NAME", f"{label}: directory name exceeds record length")
            break
        records.append(
            {
                "name": raw[33 : 33 + name_len],
                "extent": struct.unpack_from("<I", raw, 2)[0],
                "size": struct.unpack_from("<I", raw, 10)[0],
                "flags": raw[25],
                "length": length,
            }
        )
        pos += length
    return records


def _validate_iso9660(
    data: bytes,
    result: ValidationResult,
    *,
    iso_marker: str | None,
    gpt: dict | None,
) -> dict:
    total_sectors = len(data) // SECTOR_SIZE
    if len(data) % SECTOR_SIZE != 0:
        result.error("ISO_SIZE_ALIGNMENT", f"image size {len(data)} is not a multiple of 2048")
    if total_sectors < 24:
        result.error("ISO_TOO_SMALL", "image too small for ISO9660 metadata")
        return {}
    pvd = data[PVD_LBA * SECTOR_SIZE : (PVD_LBA + 1) * SECTOR_SIZE]
    if pvd[0] != 1 or pvd[1:6] != b"CD001" or pvd[6] != 1:
        result.error("ISO_PVD", "missing ISO9660 primary volume descriptor CD001 at LBA 16")
    if struct.unpack_from("<H", pvd, 128)[0] != SECTOR_SIZE:
        result.error("ISO_BLOCK_SIZE", "PVD logical block size is not 2048")
    volume_blocks_le = struct.unpack_from("<I", pvd, 80)[0]
    volume_blocks_be = struct.unpack_from(">I", pvd, 84)[0]
    if volume_blocks_le != volume_blocks_be or volume_blocks_le != total_sectors:
        result.error(
            "ISO_VOLUME_SIZE",
            f"PVD volume space size {volume_blocks_le}/{volume_blocks_be} != {total_sectors}",
        )
    root_len = pvd[156]
    root = pvd[156 : 156 + root_len] if root_len else b""
    if root_len < 34 or len(root) < 34:
        result.error("ISO_ROOT_RECORD", f"invalid PVD root directory record length {root_len}")
        return {}
    if root[0] != root_len or root[1] != 0 or root[25] & 0x02 == 0:
        result.error("ISO_ROOT_RECORD", "PVD root directory record is malformed")
    root_name_len = root[32]
    root_name = root[33 : 33 + root_name_len]
    if root_name_len != 1 or root_name != b"\x00":
        result.error("ISO_ROOT_ID", f"PVD root identifier must be single 0x00, got {root_name!r}")
    root_extent = struct.unpack_from("<I", root, 2)[0]
    root_size = struct.unpack_from("<I", root, 10)[0]
    if root_extent + (root_size + SECTOR_SIZE - 1) // SECTOR_SIZE > total_sectors:
        result.error("ISO_ROOT_BOUNDS", "root directory extent exceeds image")

    path_table_size = struct.unpack_from("<I", pvd, 132)[0]
    path_l_lba = struct.unpack_from("<I", pvd, 140)[0]
    path_m_lba = struct.unpack_from(">I", pvd, 148)[0]
    if path_table_size < 10 or path_l_lba < 16 or path_m_lba < 16:
        result.error("ISO_PATH_TABLE", "path table size/location fields are invalid")
    else:
        l_off = path_l_lba * SECTOR_SIZE
        m_off = path_m_lba * SECTOR_SIZE
        if _checked(data, l_off, 10, result, "ISO_PATH_TABLE_TRUNCATED") and _checked(
            data, m_off, 10, result, "ISO_PATH_TABLE_TRUNCATED"
        ):
            l_extent = struct.unpack_from("<I", data, l_off + 2)[0]
            m_extent = struct.unpack_from(">I", data, m_off + 2)[0]
            if data[l_off] != 1 or data[l_off + 8] != 0 or l_extent != root_extent:
                result.error("ISO_PATH_TABLE", "Type-L root path table entry is inconsistent")
            if data[m_off] != 1 or data[m_off + 8] != 0 or m_extent != root_extent:
                result.error("ISO_PATH_TABLE", "Type-M root path table entry is inconsistent")

    catalog_lba = struct.unpack_from("<I", data, BOOT_RECORD_LBA * SECTOR_SIZE + 71)[0]
    reserved_ranges: list[tuple[str, int, int]] = [
        ("ISO system area/GPT primary metadata", 0, 16),
        ("ISO volume descriptors/terminator", PVD_LBA, TERMINATOR_LBA + 1),
    ]
    path_blocks = max(1, (path_table_size + SECTOR_SIZE - 1) // SECTOR_SIZE)
    for label, path_lba in (
        ("Type-L path table", path_l_lba),
        ("Type-M path table", path_m_lba),
    ):
        if path_lba < total_sectors:
            reserved_ranges.append((label, path_lba, min(total_sectors, path_lba + path_blocks)))
    root_blocks = max(1, (root_size + SECTOR_SIZE - 1) // SECTOR_SIZE)
    if root_extent < total_sectors:
        reserved_ranges.append(
            ("ISO root directory", root_extent, min(total_sectors, root_extent + root_blocks))
        )
    if catalog_lba < total_sectors:
        reserved_ranges.append(("El Torito boot catalog", catalog_lba, catalog_lba + 1))
    header = (gpt or {}).get("header")
    if header is not None:
        entry_count = header.get("entry_count", 0)
        entry_size = header.get("entry_size", 0)
        array_sectors = (
            entry_count * entry_size + GPT_SECTOR_SIZE - 1
        ) // GPT_SECTOR_SIZE
        backup_lba = header.get("backup_lba", 0)
        entry_lba = header.get("entry_lba", 0)
        primary_ranges = [
            ("GPT primary header", 0, 2),
            ("GPT primary entry array", entry_lba, entry_lba + array_sectors),
        ]
        backup_ranges = [
            (
                "GPT backup entry array",
                backup_lba - array_sectors,
                backup_lba,
            ),
            ("GPT backup header", backup_lba, backup_lba + 1),
        ]
        for label, lba_start, lba_end in primary_ranges + backup_ranges:
            block_start = max(0, (lba_start * GPT_SECTOR_SIZE) // SECTOR_SIZE)
            block_end = min(
                total_sectors,
                (
                    lba_end * GPT_SECTOR_SIZE + SECTOR_SIZE - 1
                )
                // SECTOR_SIZE,
            )
            if block_end > block_start:
                reserved_ranges.append((label, block_start, block_end))

    root_bytes = data[
        root_extent * SECTOR_SIZE : root_extent * SECTOR_SIZE + root_size
    ]
    records = _iso_dir_records(root_bytes, result, "root")
    files: dict[str, dict] = {}
    file_records: list[dict] = []
    for record in records:
        name_raw = record["name"]
        if name_raw in (b"\x00", b"\x01"):
            continue
        try:
            name = name_raw.decode("ascii").split(";", 1)[0]
        except UnicodeDecodeError:
            result.error("ISO_DIR_NAME", f"non-ASCII root name {name_raw!r}")
            continue
        record["decoded_name"] = name
        if name in files:
            result.error(
                "ISO_DUPLICATE_FILE",
                f"duplicate ISO root file name {name} "
                f"(extents {files[name]['extent']} and {record['extent']})",
            )
        else:
            files[name] = record
        file_records.append(record)
        last_sector = record["extent"] + (record["size"] + SECTOR_SIZE - 1) // SECTOR_SIZE
        if record["extent"] < 16 or last_sector > total_sectors:
            result.error(
                "ISO_FILE_BOUNDS",
                f"file {name} extent [{record['extent']},{last_sector}) outside image",
            )
        for label, meta_start, meta_end in reserved_ranges:
            if record["extent"] < meta_end and meta_start < last_sector:
                if (
                    name == "BOOT.CAT"
                    and label == "El Torito boot catalog"
                    and record["extent"] == catalog_lba
                    and last_sector == catalog_lba + 1
                ):
                    continue
                result.error(
                    "ISO_FILE_METADATA_OVERLAP",
                    f"file {name} extent [{record['extent']},{last_sector}) overlaps "
                    f"{label} [{meta_start},{meta_end})",
                )
    for required in ("MARKER.TXT", "EFI.IMG", "BOOT.CAT"):
        if required not in files:
            result.error("ISO_FILE_MISSING", f"missing root file {required}")
    marker_record = files.get("MARKER.TXT")
    marker_content = b""
    if marker_record is not None:
        marker_content = data[
            marker_record["extent"] * SECTOR_SIZE :
            marker_record["extent"] * SECTOR_SIZE + marker_record["size"]
        ]
        if iso_marker is not None and iso_marker.encode("ascii") not in marker_content:
            result.error("ISO_MARKER_MISSING", f"/MARKER.TXT does not contain {iso_marker!r}")
        result.report["iso_marker_present"] = bool(
            iso_marker is not None and iso_marker.encode("ascii") in marker_content
        )
    # All parsed file records (including duplicate names) must not overlap.
    for i, first in enumerate(file_records):
        first_end = first["extent"] + (first["size"] + SECTOR_SIZE - 1) // SECTOR_SIZE
        for second in file_records[i + 1 :]:
            second_end = second["extent"] + (second["size"] + SECTOR_SIZE - 1) // SECTOR_SIZE
            if first["extent"] < second_end and second["extent"] < first_end:
                result.error(
                    "ISO_FILE_OVERLAP",
                    f"ISO files {first.get('decoded_name')} and "
                    f"{second.get('decoded_name')} have overlapping extents",
                )
    result.report["iso9660"] = {
        "volume_blocks": volume_blocks_le,
        "root_extent_lba": root_extent,
        "root_record_len": root_len,
        "root_id_hex": root_name.hex(),
        "files": {
            rec.get("decoded_name", rec["name"].hex()): {
                "extent_lba": rec["extent"],
                "size": rec["size"],
            }
            for rec in records
        },
    }
    result.check(
        "iso9660",
        f"PVD/root/path tables ok; root_record_len={root_len}; files={sorted(files)}",
    )
    return files


def _validate_el_torito(
    data: bytes,
    result: ValidationResult,
    files: dict[str, dict],
) -> bytes | None:
    descriptor = data[BOOT_RECORD_LBA * SECTOR_SIZE : (BOOT_RECORD_LBA + 1) * SECTOR_SIZE]
    if descriptor[0] != 0 or descriptor[1:6] != b"CD001" or descriptor[6] != 1:
        result.error("EL_TORITO_DESCRIPTOR", "El Torito boot record volume descriptor missing")
    if not descriptor[7:39].rstrip(b"\x00").startswith(b"EL TORITO SPECIFICATION"):
        result.error("EL_TORITO_DESCRIPTOR", "El Torito boot system identifier missing")
    terminator = data[TERMINATOR_LBA * SECTOR_SIZE : (TERMINATOR_LBA + 1) * SECTOR_SIZE]
    if terminator[0] != 255 or terminator[1:6] != b"CD001" or terminator[6] != 1:
        result.error("ISO_TERMINATOR", "volume descriptor set terminator missing")
    catalog_lba = struct.unpack_from("<I", descriptor, 71)[0]
    boot_cat_file = files.get("BOOT.CAT")
    if boot_cat_file is not None:
        if catalog_lba != boot_cat_file["extent"]:
            result.error(
                "EL_TORITO_CATALOG_PATH",
                f"descriptor catalog LBA {catalog_lba} != /BOOT.CAT extent "
                f"{boot_cat_file['extent']}",
            )
        if boot_cat_file["size"] < 64:
            result.error(
                "EL_TORITO_CATALOG_SIZE",
                f"/BOOT.CAT size {boot_cat_file['size']} is smaller than 64-byte catalog",
            )
    if not _checked(data, catalog_lba * SECTOR_SIZE, 64, result, "EL_TORITO_TRUNCATED"):
        return None
    catalog = data[catalog_lba * SECTOR_SIZE : catalog_lba * SECTOR_SIZE + 64]
    if boot_cat_file is not None and boot_cat_file["size"] >= 64:
        boot_cat_offset = boot_cat_file["extent"] * SECTOR_SIZE
        if _checked(data, boot_cat_offset, 64, result, "EL_TORITO_CATALOG_TRUNCATED"):
            file_catalog = data[boot_cat_offset : boot_cat_offset + 64]
            if file_catalog != catalog:
                result.error(
                    "EL_TORITO_CATALOG_CONTENT",
                    "descriptor-pointed boot catalog bytes differ from /BOOT.CAT content",
                )
    if catalog[0] != 1:
        result.error("EL_TORITO_VALIDATION", "boot catalog validation entry header is not 0x01")
    if catalog[1] != 0xEF:
        result.error("EL_TORITO_PLATFORM", f"expected EFI platform 0xEF, got 0x{catalog[1]:02x}")
    if catalog[30] != 0x55 or catalog[31] != 0xAA:
        result.error("EL_TORITO_VALIDATION", "boot catalog validation key is not 0x55AA")
    checksum_total = sum(struct.unpack("<16H", catalog[0:32])) & 0xFFFF
    if checksum_total != 0:
        result.error(
            "EL_TORITO_CHECKSUM",
            f"boot catalog validation checksum does not sum to zero (0x{checksum_total:04x})",
        )
    boot_indicator = catalog[32]
    media_type = catalog[33]
    sector_count = struct.unpack_from("<H", catalog, 38)[0]
    load_rba = struct.unpack_from("<I", catalog, 40)[0]
    if boot_indicator != 0x88:
        result.error("EL_TORITO_BOOTABLE", "initial boot catalog entry is not bootable (0x88)")
    if media_type != 0x00:
        result.error("EL_TORITO_MEDIA", "expected no-emulation media type 0, got 0x%02x" % media_type)
    if sector_count == 0:
        result.error("EL_TORITO_SECTOR_COUNT", "boot catalog sector count is zero")
    boot_bytes_size = sector_count * GPT_SECTOR_SIZE
    boot_offset = load_rba * SECTOR_SIZE
    if not _checked(data, boot_offset, boot_bytes_size, result, "EL_TORITO_BOOT_IMAGE_BOUNDS"):
        return None
    boot_image = data[boot_offset : boot_offset + boot_bytes_size]
    efi_file = files.get("EFI.IMG")
    if efi_file is not None:
        if load_rba != efi_file["extent"]:
            result.error(
                "EL_TORITO_LOAD_RBA",
                f"boot catalog load RBA {load_rba} != EFI.IMG extent {efi_file['extent']}",
            )
        expected_sectors = (efi_file["size"] + GPT_SECTOR_SIZE - 1) // GPT_SECTOR_SIZE
        if sector_count != expected_sectors:
            result.error(
                "EL_TORITO_SECTOR_COUNT",
                f"boot catalog sector count {sector_count} != EFI.IMG sectors {expected_sectors}",
            )
    result.report["el_torito"] = {
        "catalog_lba": catalog_lba,
        "platform": "efi" if catalog[1] == 0xEF else f"0x{catalog[1]:02x}",
        "media_type": media_type,
        "boot_indicator": boot_indicator,
        "load_rba": load_rba,
        "sector_count": sector_count,
    }
    result.check(
        "el_torito",
        f"catalog LBA {catalog_lba}; EFI no-emulation; load RBA {load_rba}; "
        f"{sector_count} sectors",
    )
    return boot_image


def _fat12_get(fat: bytes, index: int) -> int:
    offset = index + index // 2
    if offset + 1 >= len(fat):
        raise ValueError(f"FAT12 index {index} out of range")
    if index % 2 == 0:
        return fat[offset] | ((fat[offset + 1] & 0x0F) << 8)
    return (fat[offset] >> 4) | (fat[offset + 1] << 4)


def _fat_cluster_chain(fat: bytes, start: int, cluster_count: int) -> list[int]:
    if start < 2 or start > cluster_count + 1:
        raise ValueError(f"invalid first cluster {start}")
    chain: list[int] = []
    seen: set[int] = set()
    current = start
    max_clusters = cluster_count + 2
    while True:
        if current in seen:
            raise ValueError(f"cycle in FAT cluster chain at {current}")
        if current < 2 or current > cluster_count + 1:
            raise ValueError(f"cluster {current} outside 2..{cluster_count + 1}")
        seen.add(current)
        chain.append(current)
        if len(chain) > max_clusters:
            raise ValueError("FAT cluster chain exceeds cluster count")
        next_cluster = _fat12_get(fat, current)
        if next_cluster >= 0xFF8:
            return chain
        if next_cluster == 0 or next_cluster == 0xFF7:
            raise ValueError(f"bad FAT next cluster 0x{next_cluster:03x}")
        current = next_cluster


def _fat_dir_lookup(directory: bytes, wanted_name: bytes) -> dict | None:
    for pos in range(0, len(directory) - 31, 32):
        entry = directory[pos : pos + 32]
        if entry[0] == 0:
            break
        if entry[0] == 0xE5:
            continue
        attr = entry[11]
        if attr == 0x0F or attr & 0x08:
            continue
        name = entry[0:11]
        if name == wanted_name:
            return {
                "name": name,
                "attr": attr,
                "cluster": struct.unpack_from("<H", entry, 26)[0]
                | (struct.unpack_from("<H", entry, 20)[0] << 16),
                "size": struct.unpack_from("<I", entry, 28)[0],
            }
    return None


def _validate_pe(pe: bytes, payload_marker: str, result: ValidationResult) -> None:
    if not _checked(pe, 0, 64, result, "ESP_PAYLOAD_TRUNCATED"):
        return
    if pe[0:2] != b"MZ":
        result.error("ESP_PAYLOAD_PE", "BOOTX64.EFI does not start with MZ")
        return
    e_lfanew = struct.unpack_from("<I", pe, 0x3C)[0]
    if not _checked(pe, e_lfanew, 24, result, "ESP_PAYLOAD_PE"):
        return
    if pe[e_lfanew : e_lfanew + 4] != b"PE\x00\x00":
        result.error("ESP_PAYLOAD_PE", "BOOTX64.EFI missing PE signature")
        return
    coff = e_lfanew + 4
    machine = struct.unpack_from("<H", pe, coff)[0]
    num_sections = struct.unpack_from("<H", pe, coff + 2)[0]
    opt_size = struct.unpack_from("<H", pe, coff + 16)[0]
    if machine != 0x8664:
        result.error("ESP_PAYLOAD_PE", f"BOOTX64.EFI machine 0x{machine:04x} is not x86_64")
    opt = coff + 20
    if opt_size < 112:
        result.error(
            "ESP_PAYLOAD_PE",
            f"BOOTX64.EFI optional header size {opt_size} is too small for PE32+",
        )
        return
    if not _checked(pe, opt, opt_size, result, "ESP_PAYLOAD_PE"):
        return
    magic = struct.unpack_from("<H", pe, opt)[0]
    if magic != 0x20B:
        result.error("ESP_PAYLOAD_PE", f"BOOTX64.EFI optional magic 0x{magic:04x} is not PE32+")
    subsystem = struct.unpack_from("<H", pe, opt + 68)[0]
    if subsystem != 10:
        result.error("ESP_PAYLOAD_PE", f"BOOTX64.EFI subsystem {subsystem} is not EFI app (10)")
    entry_rva = struct.unpack_from("<I", pe, opt + 16)[0]
    section_table = opt + opt_size
    executable_ranges: list[tuple[int, int]] = []
    for index in range(num_sections):
        sec_off = section_table + index * 40
        if not _checked(pe, sec_off, 40, result, "ESP_PAYLOAD_PE"):
            return
        virtual_size = struct.unpack_from("<I", pe, sec_off + 8)[0]
        virtual_address = struct.unpack_from("<I", pe, sec_off + 12)[0]
        characteristics = struct.unpack_from("<I", pe, sec_off + 36)[0]
        if characteristics & 0x20000000:
            executable_ranges.append((virtual_address, virtual_address + max(virtual_size, 1)))
    if not any(start <= entry_rva < end for start, end in executable_ranges):
        result.error("ESP_PAYLOAD_PE", "BOOTX64.EFI entry point is not in an executable section")
    if payload_marker.encode("ascii") not in pe:
        result.error("ESP_PAYLOAD_MARKER", "ASCII payload marker missing from BOOTX64.EFI")
    if payload_marker.encode("utf-16le") not in pe:
        result.error("ESP_PAYLOAD_MARKER", "UTF-16LE payload marker missing from BOOTX64.EFI")
    result.report["efi_payload"] = {
        "machine": f"0x{machine:04x}",
        "subsystem": subsystem,
        "entry_rva": entry_rva,
        "ascii_marker_present": payload_marker.encode("ascii") in pe,
        "utf16_marker_present": payload_marker.encode("utf-16le") in pe,
    }
    result.check(
        "efi_payload",
        f"PE32+ x86_64 EFI app; entry RVA 0x{entry_rva:x}; markers present",
    )


def _validate_esp(
    esp: bytes,
    result: ValidationResult,
    *,
    payload_marker: str | None,
) -> None:
    if not _checked(esp, 0, 512, result, "ESP_FAT_TRUNCATED"):
        return
    bytes_per_sector = struct.unpack_from("<H", esp, 11)[0]
    sectors_per_cluster = esp[13]
    reserved = struct.unpack_from("<H", esp, 14)[0]
    num_fats = esp[16]
    root_entries = struct.unpack_from("<H", esp, 17)[0]
    total_sectors = struct.unpack_from("<H", esp, 19)[0]
    media = esp[21]
    sectors_per_fat = struct.unpack_from("<H", esp, 22)[0]
    if total_sectors == 0:
        total_sectors = struct.unpack_from("<I", esp, 32)[0]
    if bytes_per_sector != 512 or sectors_per_cluster == 0:
        result.error("ESP_FAT_BPB", "ESP BPB bytes-per-sector/cluster invalid")
        return
    if esp[510:512] != b"\x55\xAA":
        result.error("ESP_FAT_SIGNATURE", "ESP boot sector signature missing")
    if media != 0xF8 or reserved == 0 or num_fats == 0 or root_entries == 0 or sectors_per_fat == 0:
        result.error("ESP_FAT_BPB", "ESP BPB geometry fields invalid")
        return
    if esp[54:62] != b"FAT12   ":
        result.error("ESP_FAT_TYPE", f"ESP filesystem type is not FAT12: {esp[54:62]!r}")
    root_dir_sectors = (root_entries * 32 + bytes_per_sector - 1) // bytes_per_sector
    first_data_sector = reserved + num_fats * sectors_per_fat + root_dir_sectors
    data_sectors = total_sectors - first_data_sector
    cluster_count = data_sectors // sectors_per_cluster
    if cluster_count <= 0 or cluster_count >= 4085:
        result.error("ESP_FAT_CLUSTERS", f"FAT12 cluster count {cluster_count} invalid")
        return
    if total_sectors * bytes_per_sector > len(esp):
        result.error("ESP_FAT_BOUNDS", "FAT12 geometry exceeds boot image size")
        return
    fat_bytes_len = sectors_per_fat * bytes_per_sector
    fat_start = reserved * bytes_per_sector
    fat_copies: list[bytes] = []
    for copy_index in range(num_fats):
        start = fat_start + copy_index * fat_bytes_len
        if not _checked(esp, start, fat_bytes_len, result, "ESP_FAT_TRUNCATED"):
            return
        fat_copies.append(esp[start : start + fat_bytes_len])
    if any(copy != fat_copies[0] for copy in fat_copies[1:]):
        result.error("ESP_FAT_COPY_MISMATCH", "FAT copies differ")
    fat = fat_copies[0]
    if (_fat12_get(fat, 0) & 0xFF) != 0xF8 or _fat12_get(fat, 1) != 0xFFF:
        result.error("ESP_FAT_HEADER", "FAT12 reserved entries are not media/EOF sentinels")

    root_offset = (reserved + num_fats * sectors_per_fat) * bytes_per_sector
    root_bytes_len = root_entries * 32
    if not _checked(esp, root_offset, root_bytes_len, result, "ESP_FAT_TRUNCATED"):
        return
    root_dir = esp[root_offset : root_offset + root_bytes_len]
    data_offset = first_data_sector * bytes_per_sector
    cluster_size = sectors_per_cluster * bytes_per_sector

    def read_chain(start_cluster: int) -> bytes:
        chain = _fat_cluster_chain(fat, start_cluster, cluster_count)
        chunks = []
        for cluster in chain:
            offset = data_offset + (cluster - 2) * cluster_size
            if offset + cluster_size > len(esp):
                raise ValueError(f"cluster {cluster} outside ESP image")
            chunks.append(esp[offset : offset + cluster_size])
        return b"".join(chunks)

    try:
        efi_entry = _fat_dir_lookup(root_dir, b"EFI        ")
        if efi_entry is None or not (efi_entry["attr"] & 0x10):
            result.error("ESP_FAT_PATH", "ESP root is missing EFI directory")
            return
        efi_dir = read_chain(efi_entry["cluster"])
        boot_entry = _fat_dir_lookup(efi_dir, b"BOOT       ")
        if boot_entry is None or not (boot_entry["attr"] & 0x10):
            result.error("ESP_FAT_PATH", "ESP /EFI is missing BOOT directory")
            return
        boot_dir = read_chain(boot_entry["cluster"])
        payload_entry = _fat_dir_lookup(boot_dir, b"BOOTX64 EFI")
        if payload_entry is None or payload_entry["attr"] & 0x10:
            result.error("ESP_FAT_PATH", "ESP /EFI/BOOT/BOOTX64.EFI is missing")
            return
        payload_raw = read_chain(payload_entry["cluster"])
        payload = payload_raw[: payload_entry["size"]]
        if len(payload) != payload_entry["size"]:
            result.error("ESP_FAT_FILE_SIZE", "BOOTX64.EFI cluster chain shorter than file size")
            return
    except ValueError as exc:
        result.error("ESP_FAT_CHAIN", str(exc))
        return

    if payload_marker is not None:
        if payload_marker.encode("ascii") not in payload:
            result.error("ESP_PAYLOAD_MARKER", "payload marker missing from BOOTX64.EFI")
        _validate_pe(payload, payload_marker, result)
    result.report["esp"] = {
        "fat_type": "FAT12",
        "cluster_count": cluster_count,
        "payload_path": "/EFI/BOOT/BOOTX64.EFI",
        "payload_size": len(payload),
    }
    result.check(
        "esp",
        f"FAT12 ESP ok; cluster_count={cluster_count}; "
        f"/EFI/BOOT/BOOTX64.EFI size={len(payload)}",
    )


def _validate_marker_value(
    label: str,
    value: str | None,
    result: ValidationResult,
) -> str | None:
    if value is None:
        return None
    if (
        not isinstance(value, str)
        or not value
        or not value.isascii()
        or len(value) > MAX_MARKER_LENGTH
    ):
        result.error(
            "MARKER_INVALID",
            f"{label} must be non-empty ASCII of at most {MAX_MARKER_LENGTH} bytes",
        )
        return None
    return value


def _finish_validation(result: ValidationResult) -> ValidationResult:
    result.report["ok"] = result.ok
    result.report["errors"] = list(result.errors)
    return result


def validate_fixture(
    data: bytes,
    *,
    payload_marker: str | None = DEFAULT_PAYLOAD_MARKER,
    iso_marker: str | None = DEFAULT_ISO_MARKER,
) -> ValidationResult:
    """Structurally validate a fixture. Never mounts, boots, or executes it."""
    result = ValidationResult()
    result.report["size_bytes"] = len(data)
    result.report["sha256"] = hashlib.sha256(data).hexdigest()
    payload_marker = _validate_marker_value("payload marker", payload_marker, result)
    iso_marker = _validate_marker_value("iso marker", iso_marker, result)
    if len(data) < SECTOR_SIZE * 24 or len(data) % GPT_SECTOR_SIZE != 0:
        result.error("IMAGE_SIZE", f"invalid image size {len(data)}")
        return _finish_validation(result)
    total_lba = len(data) // GPT_SECTOR_SIZE
    mbr_entries = _validate_mbr(data, result, total_lba)
    gpt = _validate_gpt(data, result, total_lba, mbr_entries)
    files = _validate_iso9660(data, result, iso_marker=iso_marker, gpt=gpt)
    boot_image = _validate_el_torito(data, result, files)
    if boot_image is not None:
        _validate_esp(boot_image, result, payload_marker=payload_marker)
    if gpt is not None and gpt.get("esp") is not None:
        esp = gpt["esp"]
        expected_bytes = (esp["last_lba"] - esp["first_lba"] + 1) * GPT_SECTOR_SIZE
        efi_file = files.get("EFI.IMG")
        if efi_file is not None:
            if efi_file["size"] != expected_bytes:
                result.error(
                    "ESP_GPT_SIZE_MISMATCH",
                    f"GPT ESP size {expected_bytes} != EFI.IMG size {efi_file['size']}",
                )
            expected_first_lba = efi_file["extent"] * (
                SECTOR_SIZE // GPT_SECTOR_SIZE
            )
            if esp["first_lba"] != expected_first_lba:
                result.error(
                    "GPT_ESP_EXTENT_MISMATCH",
                    f"GPT ESP first LBA {esp['first_lba']} != EFI.IMG extent "
                    f"block {efi_file['extent']} (GPT LBA {expected_first_lba})",
                )
        if boot_image is not None:
            if len(boot_image) != expected_bytes:
                result.error(
                    "ESP_GPT_SIZE_MISMATCH",
                    f"GPT ESP size {expected_bytes} != El Torito boot image {len(boot_image)}",
                )
            load_rba = result.report.get("el_torito", {}).get("load_rba")
            if load_rba is not None and esp["first_lba"] != load_rba * (
                SECTOR_SIZE // GPT_SECTOR_SIZE
            ):
                result.error(
                    "GPT_ESP_EXTENT_MISMATCH",
                    f"GPT ESP first LBA {esp['first_lba']} != El Torito load RBA "
                    f"{load_rba} (GPT LBA {load_rba * (SECTOR_SIZE // GPT_SECTOR_SIZE)})",
                )
            esp_offset = esp["first_lba"] * GPT_SECTOR_SIZE
            if _checked(data, esp_offset, expected_bytes, result, "GPT_ESP_TRUNCATED"):
                if data[esp_offset : esp_offset + expected_bytes] != boot_image:
                    result.error(
                        "GPT_ESP_CONTENT_MISMATCH",
                        "GPT ESP partition bytes differ from El Torito boot image",
                    )
    return _finish_validation(result)


def _load_builder_sha256() -> str:
    return hashlib.sha256(Path(__file__).read_bytes()).hexdigest()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Build/validate the deterministic #1213 structural ISO fixture (offline only)"
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    build_parser = subparsers.add_parser("build")
    build_parser.add_argument("--output", required=True, help="output ISO path (do not commit binaries)")
    build_parser.add_argument("--manifest", help="optional JSON manifest output path")
    build_parser.add_argument("--payload-marker", default=DEFAULT_PAYLOAD_MARKER)
    build_parser.add_argument("--iso-marker", default=DEFAULT_ISO_MARKER)
    validate_parser = subparsers.add_parser("validate")
    validate_parser.add_argument("image")
    validate_parser.add_argument("--payload-marker", default=DEFAULT_PAYLOAD_MARKER)
    validate_parser.add_argument("--iso-marker", default=DEFAULT_ISO_MARKER)
    validate_parser.add_argument("--json", action="store_true", help="emit JSON report")
    args = parser.parse_args(argv)

    if args.command == "build":
        try:
            image = build_fixture(
                payload_marker=args.payload_marker,
                iso_marker=args.iso_marker,
            )
        except ValueError as exc:
            print(f"BUILD_ERROR: {exc}", file=sys.stderr)
            return 2
        output = Path(args.output)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(image)
        manifest = fixture_manifest(
            image,
            Path(__file__),
            payload_marker=args.payload_marker,
            iso_marker=args.iso_marker,
        )
        manifest["builder_sha256"] = _load_builder_sha256()
        manifest["output_path"] = str(args.output)
        if args.manifest:
            manifest_path = Path(args.manifest)
            manifest_path.parent.mkdir(parents=True, exist_ok=True)
            manifest_path.write_text(
                json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
        print(json.dumps(manifest, indent=2, sort_keys=True))
        return 0

    image = Path(args.image).read_bytes()
    result = validate_fixture(
        image,
        payload_marker=args.payload_marker,
        iso_marker=args.iso_marker,
    )
    if args.json:
        print(json.dumps(result.report, indent=2, sort_keys=True))
    else:
        if result.ok:
            print("STRUCTURAL_VALID: true (live firmware boot proof not run)")
        else:
            print("STRUCTURAL_VALID: false")
            for item in result.errors:
                print(f"{item['code']}: {item['message']}")
    return 0 if result.ok else 1


if __name__ == "__main__":
    sys.exit(main())
