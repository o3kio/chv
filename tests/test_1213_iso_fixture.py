"""Offline tests for the #1213 structural ISO fixture builder/validator.

These tests never mount or boot an image, run firmware, execute the embedded
EFI payload, or touch /dev/kvm.  They only construct bytes in memory, mutate
synthetic structures, and validate the resulting bytes with the pure-Python
validator.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/labs/iso-fixture/iso_fixture.py"

SPEC = importlib.util.spec_from_file_location("iso_fixture_1213", SCRIPT)
ISO_FIXTURE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ISO_FIXTURE)

PRIMARY_ENTRY_OFF = ISO_FIXTURE.GPT_PRIMARY_ENTRY_LBA * 512
BACKUP_ENTRY_OFF = ISO_FIXTURE.GPT_BACKUP_ENTRY_LBA * 512
ENTRY_ARRAY_BYTES = ISO_FIXTURE.GPT_ENTRY_COUNT * ISO_FIXTURE.GPT_ENTRY_SIZE


def resign_gpt(data: bytearray, *, sync_backup: bool = True) -> None:
    entries = bytes(
        data[PRIMARY_ENTRY_OFF : PRIMARY_ENTRY_OFF + ENTRY_ARRAY_BYTES]
    )
    if sync_backup:
        data[BACKUP_ENTRY_OFF : BACKUP_ENTRY_OFF + ENTRY_ARRAY_BYTES] = entries
    entries_crc = zlib.crc32(entries) & 0xFFFFFFFF
    for header_lba in (1, ISO_FIXTURE.GPT_BACKUP_HEADER_LBA):
        off = header_lba * 512
        struct.pack_into("<I", data, off + 88, entries_crc)
        header = bytearray(data[off : off + 512])
        header[16:20] = b"\x00\x00\x00\x00"
        header_crc = zlib.crc32(bytes(header[:92])) & 0xFFFFFFFF
        struct.pack_into("<I", data, off + 16, header_crc)


def add_gpt_partition(
    data: bytearray,
    *,
    index: int,
    first_lba: int,
    last_lba: int,
    type_guid: str = ISO_FIXTURE.ESP_TYPE_GUID,
    unique_guid: str = "12130000-0000-4000-8000-000000000099",
    name: str = "ISOHybrid1",
) -> None:
    off = PRIMARY_ENTRY_OFF + index * 128
    entry = bytearray(128)
    entry[0:16] = ISO_FIXTURE.guid_bytes(type_guid)
    entry[16:32] = ISO_FIXTURE.guid_bytes(unique_guid)
    struct.pack_into("<Q", entry, 32, first_lba)
    struct.pack_into("<Q", entry, 40, last_lba)
    encoded_name = name.encode("utf-16le")
    entry[56 : 56 + len(encoded_name)] = encoded_name
    data[off : off + 128] = entry


def root_record_offset(data: bytearray, wanted_name: bytes) -> int:
    base = ISO_FIXTURE.ROOT_DIR_LBA * ISO_FIXTURE.SECTOR_SIZE
    pos = 0
    while pos < ISO_FIXTURE.SECTOR_SIZE:
        length = data[base + pos]
        if length == 0:
            break
        name_len = data[base + pos + 32]
        name = bytes(data[base + pos + 33 : base + pos + 33 + name_len])
        if name == wanted_name:
            return base + pos
        pos += length
    raise AssertionError(f"root directory record {wanted_name!r} not found")


def retarget_root_file(data: bytearray, name: bytes, extent_lba: int) -> None:
    offset = root_record_offset(data, name)
    data[offset + 2 : offset + 10] = ISO_FIXTURE.both32(extent_lba)


def insert_hidden_duplicate_root_file(
    data: bytearray,
    name: bytes,
    *,
    extent_lba: int,
    size: int,
) -> None:
    """Insert a duplicate root record before the named existing record."""
    base = ISO_FIXTURE.ROOT_DIR_LBA * ISO_FIXTURE.SECTOR_SIZE
    offset = root_record_offset(data, name)
    pos = offset - base
    block = bytearray(data[base : base + ISO_FIXTURE.SECTOR_SIZE])
    length = block[pos]
    hidden = bytearray(block[pos : pos + length])
    hidden[2:10] = ISO_FIXTURE.both32(extent_lba)
    hidden[10:18] = ISO_FIXTURE.both32(size)
    rebuilt = (block[:pos] + hidden + block[pos:])[: ISO_FIXTURE.SECTOR_SIZE]
    data[base : base + ISO_FIXTURE.SECTOR_SIZE] = rebuilt


ESP_IMAGE_OFFSET = ISO_FIXTURE.ESP_ISO_LBA * ISO_FIXTURE.SECTOR_SIZE
PE_FIRST_CLUSTER = 4
PE_OFFSET_IN_ESP = (
    ISO_FIXTURE.FAT_DATA_START_SECTOR * 512 + (PE_FIRST_CLUSTER - 2) * 512
)


class ValidFixtureTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.image = ISO_FIXTURE.build_fixture()

    def test_build_is_deterministic_and_structurally_valid(self):
        second = ISO_FIXTURE.build_fixture()

        self.assertEqual(self.image, second)
        self.assertEqual(len(self.image), 262144)
        self.assertEqual(
            hashlib.sha256(self.image).hexdigest(),
            "aceb2794196671c42528f194f866d5db991c167ed22cd1e8645e78f963f993bb",
        )

        result = ISO_FIXTURE.validate_fixture(self.image)

        self.assertTrue(result.ok, result.errors)
        report = result.report
        self.assertEqual(report["iso9660"]["root_record_len"], 34)
        self.assertEqual(report["iso9660"]["root_id_hex"], "00")
        self.assertEqual(report["iso9660"]["files"]["MARKER.TXT"]["extent_lba"], 23)
        self.assertEqual(report["el_torito"]["platform"], "efi")
        self.assertEqual(report["el_torito"]["load_rba"], 32)
        self.assertEqual(report["el_torito"]["sector_count"], 256)
        self.assertEqual(len(report["gpt"]["partitions"]), 1)
        self.assertEqual(report["gpt"]["partitions"][0]["first_lba"], 128)
        self.assertEqual(report["gpt"]["partitions"][0]["last_lba"], 383)
        self.assertEqual(
            report["esp"]["payload_path"], "/EFI/BOOT/BOOTX64.EFI"
        )
        self.assertEqual(report["efi_payload"]["machine"], "0x8664")
        self.assertTrue(report["efi_payload"]["ascii_marker_present"])
        self.assertTrue(report["efi_payload"]["utf16_marker_present"])
        self.assertEqual(report["live_boot_proof"], "not_run")
        self.assertTrue(report["structural_only"])

    def test_payload_and_iso_markers_are_distinct(self):
        self.assertNotEqual(
            ISO_FIXTURE.DEFAULT_PAYLOAD_MARKER, ISO_FIXTURE.DEFAULT_ISO_MARKER
        )
        self.assertIn(ISO_FIXTURE.DEFAULT_ISO_MARKER.encode(), self.image)
        self.assertIn(
            ISO_FIXTURE.DEFAULT_PAYLOAD_MARKER.encode("utf-16le"), self.image
        )

    def test_custom_markers_validate_only_when_requested(self):
        payload = "CHV-TEST-PAYLOAD-1213"
        iso_marker = "CHV-TEST-ISO-MARKER-1213"
        image = ISO_FIXTURE.build_fixture(
            payload_marker=payload, iso_marker=iso_marker
        )

        matching = ISO_FIXTURE.validate_fixture(
            image, payload_marker=payload, iso_marker=iso_marker
        )
        self.assertTrue(matching.ok, matching.errors)

        default_checked = ISO_FIXTURE.validate_fixture(image)
        self.assertFalse(default_checked.ok)
        self.assertIn("ISO_MARKER_MISSING", default_checked.error_codes())
        self.assertIn("ESP_PAYLOAD_MARKER", default_checked.error_codes())

    def test_cli_build_and_validate_emit_manifest_without_committing_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmpdir = Path(tmp)
            image_path = tmpdir / "fixture.iso"
            manifest_path = tmpdir / "manifest.json"
            build = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "build",
                    "--output",
                    str(image_path),
                    "--manifest",
                    str(manifest_path),
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(build.returncode, 0, build.stderr)
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(manifest["schema"], "chv-iso-fixture-v1")
            self.assertTrue(manifest["structural_only"])
            self.assertEqual(manifest["live_boot_proof"], "not_run")
            self.assertEqual(
                manifest["sha256"],
                hashlib.sha256(image_path.read_bytes()).hexdigest(),
            )
            self.assertEqual(len(manifest["builder_sha256"]), 64)

            validate = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "validate",
                    str(image_path),
                    "--json",
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(validate.returncode, 0, validate.stdout + validate.stderr)
            report = json.loads(validate.stdout)
            self.assertTrue(report["ok"])
            self.assertEqual(report["sha256"], manifest["sha256"])

    def test_cli_custom_markers_drive_manifest_and_validation(self):
        payload = "CHV-CLI-CUSTOM-PAYLOAD-1213"
        iso_marker = "CHV-CLI-CUSTOM-ISO-1213"
        with tempfile.TemporaryDirectory() as tmp:
            tmpdir = Path(tmp)
            image_path = tmpdir / "custom.iso"
            manifest_path = tmpdir / "manifest.json"
            build = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "build",
                    "--output",
                    str(image_path),
                    "--manifest",
                    str(manifest_path),
                    "--payload-marker",
                    payload,
                    "--iso-marker",
                    iso_marker,
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(build.returncode, 0, build.stderr)
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            image = image_path.read_bytes()
            self.assertEqual(manifest["payload_marker"], payload)
            self.assertEqual(manifest["iso_marker"], iso_marker)
            self.assertIn(payload.encode("utf-16le"), image)
            self.assertIn(iso_marker.encode("ascii"), image)
            self.assertEqual(
                manifest["sha256"], hashlib.sha256(image).hexdigest()
            )

            custom_validate = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "validate",
                    str(image_path),
                    "--json",
                    "--payload-marker",
                    payload,
                    "--iso-marker",
                    iso_marker,
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(
                custom_validate.returncode,
                0,
                custom_validate.stdout + custom_validate.stderr,
            )
            report = json.loads(custom_validate.stdout)
            self.assertTrue(report["ok"])
            self.assertEqual(report["errors"], [])

            default_validate = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "validate",
                    str(image_path),
                    "--json",
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(default_validate.returncode, 1)
            default_report = json.loads(default_validate.stdout)
            self.assertFalse(default_report["ok"])
            codes = {item["code"] for item in default_report["errors"]}
            self.assertIn("ISO_MARKER_MISSING", codes)
            self.assertIn("ESP_PAYLOAD_MARKER", codes)


class InvalidFixtureRejectionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.valid = ISO_FIXTURE.build_fixture()

    def test_rejects_known_invalid_gpt_entry_array_overlap_shape(self):
        # Regression shape from the failed Wave 9 fixture: a GPT partition
        # starts inside the GPT entry array instead of after first usable LBA.
        data = bytearray(self.valid)
        off = PRIMARY_ENTRY_OFF
        struct.pack_into("<Q", data, off + 32, 2)
        struct.pack_into("<Q", data, off + 40, 383)
        resign_gpt(data)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        codes = result.error_codes()
        self.assertIn("GPT_OVERLAP_ENTRY_ARRAY", codes)
        self.assertIn("GPT_PARTITION_OUT_OF_USABLE", codes)

    def test_rejects_overlapping_gpt_partitions(self):
        data = bytearray(self.valid)
        add_gpt_partition(data, index=1, first_lba=200, last_lba=300)
        resign_gpt(data)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("GPT_PARTITION_OVERLAP", result.error_codes())

    def test_rejects_overlapping_mbr_partitions(self):
        data = bytearray(self.valid)
        # Keep protective 0xEE entry and add an overlapping 0xEF entry, the
        # classic invalid hybrid MBR shape reported by sgdisk.
        off = 446 + 16
        data[off] = 0x00
        data[off + 4] = 0xEF
        struct.pack_into("<I", data, off + 8, 136)
        struct.pack_into("<I", data, off + 12, 64)
        data[510:512] = b"\x55\xAA"

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("MBR_PARTITION_OVERLAP", result.error_codes())

    def test_rejects_bad_gpt_header_crc(self):
        data = bytearray(self.valid)
        data[512 + 20] ^= 0xFF  # reserved field within header_size 92; breaks CRC

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("GPT_HEADER_CRC", result.error_codes())

    def test_rejects_gpt_primary_backup_mismatch(self):
        data = bytearray(self.valid)
        add_gpt_partition(data, index=1, first_lba=400, last_lba=420)
        resign_gpt(data, sync_backup=False)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("GPT_BACKUP_ENTRY_MISMATCH", result.error_codes())

    def test_rejects_bad_el_torito_catalog_checksum(self):
        data = bytearray(self.valid)
        catalog_off = ISO_FIXTURE.BOOT_CATALOG_LBA * 2048
        data[catalog_off + 28] ^= 0x01

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("EL_TORITO_CHECKSUM", result.error_codes())

    def test_rejects_missing_iso_marker(self):
        data = bytearray(self.valid)
        marker_off = ISO_FIXTURE.MARKER_FILE_LBA * 2048
        marker = b"CHV-ISO-FIXTURE-MARKER-1213-PRESENT"
        data[marker_off : marker_off + len(marker)] = b"X" * len(marker)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("ISO_MARKER_MISSING", result.error_codes())

    def test_rejects_truncated_image(self):
        result = ISO_FIXTURE.validate_fixture(self.valid[:1000])

        self.assertFalse(result.ok)
        self.assertIn("IMAGE_SIZE", result.error_codes())

    def test_truncated_image_json_report_is_complete(self):
        direct = ISO_FIXTURE.validate_fixture(self.valid[:1000])
        self.assertFalse(direct.ok)
        self.assertIs(direct.report["ok"], False)
        self.assertIsInstance(direct.report["errors"], list)
        self.assertIn(
            "IMAGE_SIZE", {item["code"] for item in direct.report["errors"]}
        )

        with tempfile.TemporaryDirectory() as tmp:
            bad_path = Path(tmp) / "truncated.iso"
            bad_path.write_bytes(b"\x00" * 1000)
            validate = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "validate",
                    str(bad_path),
                    "--json",
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(validate.returncode, 1)
            report = json.loads(validate.stdout)
            self.assertIs(report["ok"], False)
            self.assertIn("errors", report)
            self.assertIn(
                "IMAGE_SIZE", {item["code"] for item in report["errors"]}
            )

    def test_rejects_iso_file_extent_overlapping_metadata_and_gpt(self):
        backup_block = (
            ISO_FIXTURE.GPT_BACKUP_ENTRY_LBA * 512
        ) // ISO_FIXTURE.SECTOR_SIZE
        for target_lba in (
            ISO_FIXTURE.PVD_LBA,
            ISO_FIXTURE.PATH_TABLE_L_LBA,
            ISO_FIXTURE.PATH_TABLE_M_LBA,
            ISO_FIXTURE.ROOT_DIR_LBA,
            ISO_FIXTURE.BOOT_CATALOG_LBA,
            backup_block,
        ):
            with self.subTest(target_lba=target_lba):
                data = bytearray(self.valid)
                retarget_root_file(data, b"MARKER.TXT;1", target_lba)
                # Skip marker-content checking so the failure is isolated to
                # structural metadata overlap rather than missing marker bytes.
                result = ISO_FIXTURE.validate_fixture(
                    bytes(data), iso_marker=None
                )

                self.assertFalse(result.ok)
                self.assertIn(
                    "ISO_FILE_METADATA_OVERLAP", result.error_codes()
                )

    def test_rejects_duplicate_root_filenames_with_hidden_overlap(self):
        data = bytearray(self.valid)
        marker_off = root_record_offset(data, b"MARKER.TXT;1")
        marker_size = struct.unpack_from("<I", data, marker_off + 10)[0]
        insert_hidden_duplicate_root_file(
            data,
            b"MARKER.TXT;1",
            extent_lba=ISO_FIXTURE.ESP_ISO_LBA,
            size=marker_size,
        )

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        codes = result.error_codes()
        self.assertIn("ISO_DUPLICATE_FILE", codes)
        self.assertIn("ISO_FILE_OVERLAP", codes)

    def test_rejects_retargeted_el_torito_catalog_path(self):
        data = bytearray(self.valid)
        src = ISO_FIXTURE.BOOT_CATALOG_LBA * ISO_FIXTURE.SECTOR_SIZE
        dst_lba = 24
        dst = dst_lba * ISO_FIXTURE.SECTOR_SIZE
        data[dst : dst + 64] = data[src : src + 64]
        retarget_root_file(data, b"BOOT.CAT;1", dst_lba)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("EL_TORITO_CATALOG_PATH", result.error_codes())

    def test_rejects_el_torito_catalog_content_mismatch(self):
        data = bytearray(self.valid)
        src = ISO_FIXTURE.BOOT_CATALOG_LBA * ISO_FIXTURE.SECTOR_SIZE
        new_lba = 24
        dst = new_lba * ISO_FIXTURE.SECTOR_SIZE
        data[dst : dst + 64] = data[src : src + 64]
        struct.pack_into(
            "<I",
            data,
            ISO_FIXTURE.BOOT_RECORD_LBA * ISO_FIXTURE.SECTOR_SIZE + 71,
            new_lba,
        )
        data[src] ^= 0x01  # alter /BOOT.CAT file content at old extent

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        codes = result.error_codes()
        self.assertIn("EL_TORITO_CATALOG_PATH", codes)
        self.assertIn("EL_TORITO_CATALOG_CONTENT", codes)

    def test_rejects_shifted_gpt_esp_first_lba(self):
        data = bytearray(self.valid)
        off = PRIMARY_ENTRY_OFF
        struct.pack_into("<Q", data, off + 32, 136)
        struct.pack_into("<Q", data, off + 40, 391)
        resign_gpt(data)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        self.assertIn("GPT_ESP_EXTENT_MISMATCH", result.error_codes())

    def test_rejects_gpt_esp_size_mismatch(self):
        data = bytearray(self.valid)
        off = PRIMARY_ENTRY_OFF
        struct.pack_into("<Q", data, off + 32, ISO_FIXTURE.ESP_START_LBA)
        struct.pack_into("<Q", data, off + 40, ISO_FIXTURE.ESP_LAST_LBA - 1)
        resign_gpt(data)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        codes = result.error_codes()
        self.assertIn("ESP_GPT_SIZE_MISMATCH", codes)
        self.assertIn("GPT_ESP_CONTENT_MISMATCH", codes)

    def test_rejects_gpt_esp_content_mismatch(self):
        data = bytearray(self.valid)
        off = PRIMARY_ENTRY_OFF
        struct.pack_into("<Q", data, off + 32, ISO_FIXTURE.ESP_START_LBA + 8)
        struct.pack_into(
            "<Q",
            data,
            off + 40,
            ISO_FIXTURE.ESP_START_LBA + 8
            + (ISO_FIXTURE.ESP_LAST_LBA - ISO_FIXTURE.ESP_START_LBA),
        )
        resign_gpt(data)

        result = ISO_FIXTURE.validate_fixture(bytes(data))

        self.assertFalse(result.ok)
        codes = result.error_codes()
        self.assertIn("GPT_ESP_EXTENT_MISMATCH", codes)
        self.assertIn("GPT_ESP_CONTENT_MISMATCH", codes)

    def test_unaligned_image_json_report_is_complete(self):
        for appended, expected_code in (
            (b"\x00" * 512, "ISO_SIZE_ALIGNMENT"),
            (b"\x00", "IMAGE_SIZE"),
        ):
            image = self.valid + appended
            with self.subTest(expected_code=expected_code, length=len(image)):
                direct = ISO_FIXTURE.validate_fixture(image)
                self.assertFalse(direct.ok)
                self.assertIs(direct.report["ok"], False)
                self.assertIn(
                    expected_code,
                    {item["code"] for item in direct.report["errors"]},
                )

                with tempfile.TemporaryDirectory() as tmp:
                    bad_path = Path(tmp) / "unaligned.iso"
                    bad_path.write_bytes(image)
                    validate = subprocess.run(
                        [
                            sys.executable,
                            "-B",
                            str(SCRIPT),
                            "validate",
                            str(bad_path),
                            "--json",
                        ],
                        check=False,
                        capture_output=True,
                        text=True,
                    )
                    self.assertEqual(validate.returncode, 1)
                    report = json.loads(validate.stdout)
                    self.assertIs(report["ok"], False)
                    self.assertIn(
                        expected_code,
                        {item["code"] for item in report["errors"]},
                    )

    def test_malformed_or_truncated_pe_is_structured_error(self):
        cases = []
        # e_lfanew at len(pe)-24 with a zero optional-header size: previously
        # crashed with struct.error while reading the optional-header magic.
        data = bytearray(self.valid)
        pe_off = ESP_IMAGE_OFFSET + PE_OFFSET_IN_ESP
        pe_len = 1536
        e_lfanew = pe_len - 24
        struct.pack_into("<I", data, pe_off + 0x3C, e_lfanew)
        data[pe_off + e_lfanew : pe_off + e_lfanew + 4] = b"PE\x00\x00"
        coff = pe_off + e_lfanew + 4
        struct.pack_into("<H", data, coff, 0x8664)
        struct.pack_into("<H", data, coff + 2, 1)
        struct.pack_into("<H", data, coff + 16, 0)
        cases.append(data)
        # Optional-header size that extends past the truncated PE file.
        data = bytearray(self.valid)
        struct.pack_into("<H", data, pe_off + 0x94, 0xFFFF)
        cases.append(data)

        for case in cases:
            result = ISO_FIXTURE.validate_fixture(bytes(case))
            self.assertFalse(result.ok)
            self.assertIn("ESP_PAYLOAD_PE", result.error_codes())
            self.assertIs(result.report["ok"], False)
            self.assertIsInstance(result.report["errors"], list)

    def test_invalid_markers_return_structured_errors(self):
        for marker_args in (
            {"iso_marker": "CHV-\u2603"},
            {"payload_marker": "CHV-\u2603"},
            {"iso_marker": "X" * (ISO_FIXTURE.MAX_MARKER_LENGTH + 1)},
        ):
            with self.subTest(marker_args=marker_args):
                result = ISO_FIXTURE.validate_fixture(self.valid, **marker_args)
                self.assertFalse(result.ok)
                self.assertIn("MARKER_INVALID", result.error_codes())
                self.assertIs(result.report["ok"], False)
                self.assertIsInstance(result.report["errors"], list)

        with tempfile.TemporaryDirectory() as tmp:
            image_path = Path(tmp) / "fixture.iso"
            image_path.write_bytes(self.valid)
            validate = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT),
                    "validate",
                    str(image_path),
                    "--json",
                    "--iso-marker",
                    "CHV-\u2603",
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(validate.returncode, 1)
            report = json.loads(validate.stdout)
            self.assertIs(report["ok"], False)
            self.assertIn(
                "MARKER_INVALID", {item["code"] for item in report["errors"]}
            )


if __name__ == "__main__":
    unittest.main()
