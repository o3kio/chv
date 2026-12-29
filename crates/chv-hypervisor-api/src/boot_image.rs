//! Firmware-boot artifact inspection.
//!
//! Firmware boot (Cloud Hypervisor `payload.firmware`) delegates the boot
//! loader and kernel selection to the guest image, so the image must expose an
//! EFI system partition (ESP). The firmware shipped with CHV is the edk2 UEFI
//! build; it has no BIOS/legacy fallback and cannot boot a BIOS-only image.
//! This module inspects the declared boot artifacts before a VMM process or
//! its API socket is created and refuses a create whose raw disks
//! definitively lack an ESP. The create's transient runtime directory and
//! volume sessions may already have been prepared by the caller; a refusal
//! unwinds them, so no VMM or attachment is left behind.
//!
//! The check is deliberately conservative (fail closed only on positive
//! evidence):
//!
//! - a raw GPT or MBR image whose partition table proves there is no ESP is
//!   refused with [`ChvError::BootArtifactMissingEsp`];
//! - a partitionless/superfloppy FAT image, a qcow2 container, or a declared
//!   non-raw format is not inspected and is accepted with a warning that
//!   bootability was not proven;
//! - an unreadable or malformed image is refused with
//!   [`ChvError::BootArtifactProbeFailed`].
//!
//! This is an artifact-shape inspection, not a boot guarantee: a disk with an
//! ESP can still fail to boot, and this module never executes firmware.

use crate::seed::QCOW2_MAGIC;
use crate::VmConfig;
use chv_errors::ChvError;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use tracing::{debug, warn};

/// Sector size assumed by MBR/GPT. Most images use 512-byte logical sectors;
/// a 4Kn GPT places its header at byte 4096 and scales entry LBAs by 4096
/// (detected below). The MBR structure itself still lives in the first 512
/// bytes of LBA0.
const SECTOR_SIZE: usize = 512;
/// 4Kn logical-sector size used when the GPT header is not at byte 512.
const GPT_4KN_SECTOR_SIZE: usize = 4096;

/// MBR signature (`0x55 0xAA` at offset 510).
const MBR_SIGNATURE: [u8; 2] = [0x55, 0xAA];
/// MBR partition entry array offset and stride.
const MBR_PARTITION_OFFSET: usize = 446;
const MBR_PARTITION_STRIDE: usize = 16;
/// MBR partition type: GPT protective partition.
const MBR_TYPE_PROTECTIVE: u8 = 0xEE;
/// MBR partition type: EFI system partition.
const MBR_TYPE_ESP: u8 = 0xEF;
/// MBR partition types that commonly describe a FAT filesystem. A raw FAT
/// image can be a legitimate partitionless "superfloppy" ESP, so these are
/// indeterminate rather than a rejection.
const MBR_FAT_TYPES: [u8; 6] = [0x01, 0x04, 0x06, 0x0B, 0x0C, 0x0E];

/// ext4 superblock location and magic (`0xEF53`). A direct ext4 filesystem
/// cannot be an ESP, so this is positive no-ESP evidence.
const EXT4_SUPERBLOCK_OFFSET: u64 = 1024;
const EXT4_MAGIC_OFFSET: u64 = 0x38;
const EXT4_MAGIC: [u8; 2] = [0x53, 0xEF];

/// GPT partition entry field: first LBA (little-endian `u64`).
const GPT_ENTRY_FIRST_LBA_OFFSET: usize = 32;

/// GPT header signature at LBA1.
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
/// Minimum/sane GPT header size (the v1.0 header is 92 bytes).
const GPT_MIN_HEADER_SIZE: usize = 92;
/// GPT header fields (little-endian byte offsets).
const GPT_HEADER_SIZE_OFFSET: usize = 12;
const GPT_HEADER_CRC_OFFSET: usize = 16;
const GPT_ENTRIES_LBA_OFFSET: usize = 72;
const GPT_NUM_ENTRIES_OFFSET: usize = 80;
const GPT_ENTRY_SIZE_OFFSET: usize = 84;
const GPT_ENTRIES_CRC_OFFSET: usize = 88;
/// Bounds that keep the entry read small and well-formed.
const GPT_MIN_ENTRY_SIZE: usize = 128;
const GPT_MAX_ENTRY_SIZE: usize = 4096;
const GPT_MAX_ENTRIES: u32 = 4096;
const GPT_MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;

/// EFI system partition type GUID
/// `C12A7328-F81F-11D2-BA4B-00A0C93EC93B` in mixed-endian GPT byte order.
const GPT_ESP_TYPE_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// The result of inspecting one declared boot disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EspVerdict {
    /// The raw image's partition table contains an EFI system partition.
    EspFound,
    /// The raw image has a readable partition table that proves it has no
    /// EFI system partition.
    NoEsp { detail: String },
    /// The image shape cannot be classified from its partition table (a
    /// partitionless/direct-filesystem image, a declared non-raw format, or
    /// a qcow2 container).
    NotApplicable { detail: String },
}

/// Inspect one disk and report whether it exposes an ESP.
///
/// `declared_image_type` is the caller's declared format (`raw`/`qcow2`); a
/// declaration wins over magic detection. Only bounded metadata is read:
/// LBA0, the GPT header, and the GPT entry array.
///
/// # Errors
///
/// [`ChvError::BootArtifactProbeFailed`] when the file cannot be opened/read
/// or a protective-MBR GPT is malformed (bad signature, impossible sizes, or
/// out-of-bounds entries). A malformed image is never reported as a
/// verdict: the create fails closed instead.
pub fn inspect_boot_disk(
    path: &Path,
    declared_image_type: Option<&str>,
) -> Result<EspVerdict, ChvError> {
    if let Some(declared) = declared_image_type {
        let declared = declared.trim().to_ascii_lowercase();
        match declared.as_str() {
            "raw" | "" => {}
            "qcow2" => {
                return Ok(EspVerdict::NotApplicable {
                    detail: "qcow2 image not inspected".to_string(),
                })
            }
            other => {
                return Ok(EspVerdict::NotApplicable {
                    detail: format!("declared image type '{other}' is not raw; not inspected"),
                })
            }
        }
    }

    let mut file =
        File::open(path).map_err(|e| probe_failed(path, format!("cannot open image: {e}")))?;
    let file_len = file
        .metadata()
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len());

    let magic = read_exact_at(&mut file, path, 0, QCOW2_MAGIC.len(), "qcow2 magic")?;
    if magic.as_slice() == QCOW2_MAGIC {
        return Ok(EspVerdict::NotApplicable {
            detail: "qcow2 image not inspected".to_string(),
        });
    }
    let lba0 = read_exact_at(&mut file, path, 0, SECTOR_SIZE, "LBA0")?;
    if lba0[510..512] != MBR_SIGNATURE {
        // A direct ext4 filesystem cannot be an ESP (edk2 reads FAT), so the
        // superblock magic is positive no-ESP evidence. Every other
        // partitionless shape (unknown, zeroed, FAT-like) stays indeterminate.
        if read_optional_at(&mut file, EXT4_SUPERBLOCK_OFFSET + EXT4_MAGIC_OFFSET, 2)
            .is_some_and(|magic| magic == EXT4_MAGIC)
        {
            return Ok(EspVerdict::NoEsp {
                detail: "direct ext4 filesystem (no partition table) cannot carry an ESP"
                    .to_string(),
            });
        }
        return Ok(EspVerdict::NotApplicable {
            detail: "no MBR partition table (partitionless or empty image)".to_string(),
        });
    }

    // A FAT superfloppy (partitionless FAT12/16/32 image) is a valid
    // removable-media ESP shape. Its boot code can overlap the MBR entry
    // area, so detect the BPB before interpreting bytes 446..510 as a
    // partition table; otherwise a real superfloppy with boot-code bytes
    // that look like partition types would be misclassified as MBR.
    if is_fat_superfloppy(&lba0) {
        return Ok(EspVerdict::NotApplicable {
            detail: "FAT superfloppy BPB at LBA0 may itself be an ESP; not inspected further"
                .to_string(),
        });
    }

    let partition_types = mbr_partition_types(&lba0);
    if partition_types.contains(&MBR_TYPE_PROTECTIVE) {
        let sector_size = detect_gpt_sector_size(&mut file, path)?;
        return inspect_gpt(&mut file, path, file_len, sector_size);
    }

    if partition_types.is_empty() {
        return Ok(EspVerdict::NotApplicable {
            detail: "MBR has no partition entries (direct filesystem or empty image)".to_string(),
        });
    }
    if partition_types.contains(&MBR_TYPE_ESP) {
        return Ok(EspVerdict::EspFound);
    }
    if let Some(fat) = partition_types
        .iter()
        .find(|partition_type| MBR_FAT_TYPES.contains(partition_type))
    {
        return Ok(EspVerdict::NotApplicable {
            detail: format!(
                "MBR FAT partition type 0x{fat:02X} may carry a superfloppy/ESP; not inspected"
            ),
        });
    }
    Ok(EspVerdict::NoEsp {
        detail: format!(
            "MBR partition types [{}] contain no EFI system partition (0xEF)",
            format_partition_types(&partition_types)
        ),
    })
}

/// Validate the firmware-boot target before a VMM process/socket exists.
///
/// No-op for direct-kernel boot (`firmware_path == None`). For firmware boot
/// every attached disk is inspected and the verdicts are applied in this
/// order:
///
/// - `EspFound` on any disk accepts the target, even if another disk could
///   not be probed;
/// - otherwise a probe error on any disk is returned as
///   [`ChvError::BootArtifactProbeFailed`];
/// - otherwise any indeterminate disk (partitionless/qcow2/non-raw) accepts
///   the target with a warning that bootability was not proven;
/// - otherwise, when every attached disk is definitive (`NoEsp`), the target
///   is refused with [`ChvError::BootArtifactMissingEsp`] naming the disk(s).
///
/// Data disks are allowed to have no ESP; a single ESP disk is enough. The
/// check never requires a particular disk to be the boot volume.
pub fn validate_firmware_boot_target(config: &VmConfig) -> Result<(), ChvError> {
    if config.firmware_path.is_none() {
        return Ok(());
    }

    let mut esp_disk: Option<&Path> = None;
    let mut probe_error: Option<ChvError> = None;
    let mut missing_esp = Vec::new();
    let mut indeterminate = Vec::new();

    for disk in &config.disks {
        let verdict = match inspect_boot_disk(&disk.path, disk.image_type.as_deref()) {
            Ok(verdict) => verdict,
            Err(error) => {
                // Collect the error instead of returning early: an ESP on
                // another disk still accepts the target (the contract says
                // "an ESP on any disk accepts"), so a probe failure on one
                // disk must not override positive boot evidence elsewhere.
                probe_error.get_or_insert(error);
                continue;
            }
        };
        match &verdict {
            EspVerdict::EspFound => {
                esp_disk = Some(&disk.path);
                debug!(
                    vm_id = %config.vm_id,
                    disk = %disk.path.display(),
                    "firmware boot preflight: EFI system partition found"
                );
            }
            EspVerdict::NoEsp { detail } => {
                debug!(
                    vm_id = %config.vm_id,
                    disk = %disk.path.display(),
                    %detail,
                    "firmware boot preflight: no EFI system partition"
                );
                missing_esp.push(format!("{} ({detail})", disk.path.display()));
            }
            EspVerdict::NotApplicable { detail } => {
                debug!(
                    vm_id = %config.vm_id,
                    disk = %disk.path.display(),
                    %detail,
                    "firmware boot preflight: image shape not inspected"
                );
                indeterminate.push(disk.path.display().to_string());
            }
        }
    }

    if let Some(disk) = esp_disk {
        debug!(
            vm_id = %config.vm_id,
            disk = %disk.display(),
            "firmware boot preflight accepted: EFI system partition present"
        );
        return Ok(());
    }
    if let Some(error) = probe_error {
        return Err(error);
    }

    // Refuse only when every attached disk produced a definitive verdict.
    // If any disk was indeterminate (qcow2, partitionless/FAT-like, declared
    // non-raw), the boot volume may be that disk: a no-ESP verdict on another
    // disk is not proof that the target cannot boot. Accept with a warning.
    if !indeterminate.is_empty() {
        warn!(
            vm_id = %config.vm_id,
            disks = %indeterminate.join(", "),
            "firmware boot preflight: bootability not proven (disk(s) could not be inspected for an ESP); accepting without an ESP guarantee"
        );
        return Ok(());
    }
    if !missing_esp.is_empty() {
        return Err(ChvError::BootArtifactMissingEsp {
            detail: missing_esp.join("; "),
        });
    }

    // No disks were attached at all: nothing to inspect, so bootability is
    // likewise unproven rather than a positive no-ESP verdict.
    warn!(
        vm_id = %config.vm_id,
        disks = "<none>",
        "firmware boot preflight: bootability not proven (no disks attached); accepting without an ESP guarantee"
    );
    Ok(())
}

/// Locate the GPT header and return the logical sector size it uses.
///
/// 512-byte images put the header at byte 512. A 4Kn image puts it at byte
/// 4096 and scales every entry LBA by 4096. Only the header's signature is
/// used for detection; absent both, this is the existing probe failure.
fn detect_gpt_sector_size(file: &mut File, path: &Path) -> Result<usize, ChvError> {
    let at_512 = read_exact_at(
        file,
        path,
        SECTOR_SIZE as u64,
        GPT_SIGNATURE.len(),
        "GPT header",
    )?;
    if at_512.as_slice() == GPT_SIGNATURE {
        return Ok(SECTOR_SIZE);
    }
    if read_optional_at(file, GPT_4KN_SECTOR_SIZE as u64, GPT_SIGNATURE.len())
        .is_some_and(|signature| signature.as_slice() == GPT_SIGNATURE)
    {
        return Ok(GPT_4KN_SECTOR_SIZE);
    }
    Err(probe_failed(
        path,
        "protective MBR present but the GPT header signature is missing at LBA1 (512-byte or 4096-byte sectors)",
    ))
}

fn inspect_gpt(
    file: &mut File,
    path: &Path,
    file_len: Option<u64>,
    sector_size: usize,
) -> Result<EspVerdict, ChvError> {
    let header_offset = sector_size as u64;
    let prefix = read_exact_at(
        file,
        path,
        header_offset,
        GPT_MIN_HEADER_SIZE,
        "GPT header prefix",
    )?;
    if &prefix[..8] != GPT_SIGNATURE {
        return Err(probe_failed(
            path,
            "protective MBR present but the GPT header signature is missing",
        ));
    }

    let header_size = read_u32(&prefix, GPT_HEADER_SIZE_OFFSET) as usize;
    if !(GPT_MIN_HEADER_SIZE..=sector_size).contains(&header_size) {
        return Err(probe_failed(
            path,
            format!("GPT header size {header_size} is out of range for {sector_size}-byte sectors"),
        ));
    }
    // GPT permits a header as large as the logical sector (for example 4096
    // bytes on 4Kn media), so read the full HeaderSize after the prefix
    // established it and CRC the whole header.
    let header = read_exact_at(file, path, header_offset, header_size, "GPT header")?;

    let stored_header_crc = read_u32(&header, GPT_HEADER_CRC_OFFSET);
    let mut header_for_crc = header[..header_size].to_vec();
    header_for_crc[GPT_HEADER_CRC_OFFSET..GPT_HEADER_CRC_OFFSET + 4].fill(0);
    if crc32fast::hash(&header_for_crc) != stored_header_crc {
        return Err(probe_failed(path, "GPT header CRC32 mismatch"));
    }

    let entries_lba = read_u64(&header, GPT_ENTRIES_LBA_OFFSET);
    let num_entries = read_u32(&header, GPT_NUM_ENTRIES_OFFSET);
    let entry_size = read_u32(&header, GPT_ENTRY_SIZE_OFFSET) as usize;
    let stored_entries_crc = read_u32(&header, GPT_ENTRIES_CRC_OFFSET);

    if entries_lba < 2 {
        return Err(probe_failed(
            path,
            format!("GPT entry array LBA {entries_lba} overlaps the protective MBR/header"),
        ));
    }
    if num_entries == 0 || num_entries > GPT_MAX_ENTRIES {
        return Err(probe_failed(
            path,
            format!("GPT entry count {num_entries} is out of range"),
        ));
    }
    if !(GPT_MIN_ENTRY_SIZE..=GPT_MAX_ENTRY_SIZE).contains(&entry_size)
        || !entry_size.is_multiple_of(8)
    {
        return Err(probe_failed(
            path,
            format!("GPT entry size {entry_size} is out of range"),
        ));
    }
    let total_bytes = (num_entries as usize)
        .checked_mul(entry_size)
        .filter(|total| *total <= GPT_MAX_ENTRY_BYTES)
        .ok_or_else(|| probe_failed(path, "GPT entry array exceeds the inspection bound"))?;

    let offset = entries_lba
        .checked_mul(sector_size as u64)
        .ok_or_else(|| probe_failed(path, "GPT entry array offset overflows"))?;
    if let Some(file_len) = file_len {
        let end = offset
            .checked_add(total_bytes as u64)
            .ok_or_else(|| probe_failed(path, "GPT entry array end offset overflows"))?;
        if end > file_len {
            return Err(probe_failed(
                path,
                format!(
                    "GPT entry array ({num_entries} x {entry_size} bytes at LBA {entries_lba}) is outside the image"
                ),
            ));
        }
    }

    let entries = read_exact_at(file, path, offset, total_bytes, "GPT entry array")?;
    if crc32fast::hash(&entries) != stored_entries_crc {
        return Err(probe_failed(path, "GPT entry array CRC32 mismatch"));
    }
    if entries
        .chunks_exact(entry_size)
        .any(|entry| entry[..16] == GPT_ESP_TYPE_GUID)
    {
        return Ok(EspVerdict::EspFound);
    }

    // edk2 may also boot a removable-media FAT partition, so a non-ESP entry
    // whose first sector carries a FAT boot sector is indeterminate rather
    // than proof that the disk cannot boot. Only a GPT with no ESP and no
    // FAT-like partition is a definitive no-ESP verdict.
    let mut uninspectable_lba = None;
    for entry in entries.chunks_exact(entry_size) {
        if entry[..16].iter().all(|byte| *byte == 0) {
            continue;
        }
        let first_lba = read_u64(entry, GPT_ENTRY_FIRST_LBA_OFFSET);
        match read_optional_at(
            file,
            first_lba.saturating_mul(sector_size as u64),
            SECTOR_SIZE,
        ) {
            Some(sector) if has_fat_boot_sector_label(&sector) => {
                return Ok(EspVerdict::NotApplicable {
                    detail: format!(
                        "GPT partition at LBA {first_lba} carries a FAT boot sector and may be bootable as a removable-media ESP; not inspected further"
                    ),
                })
            }
            Some(_) => {}
            None => {
                uninspectable_lba.get_or_insert(first_lba);
            }
        }
    }
    if let Some(first_lba) = uninspectable_lba {
        return Ok(EspVerdict::NotApplicable {
            detail: format!(
                "GPT partition at LBA {first_lba} could not be read for FAT-boot-sector inspection"
            ),
        });
    }

    Ok(EspVerdict::NoEsp {
        detail: format!(
            "GPT has {num_entries} entries and none has the EFI system partition type GUID or a FAT boot sector"
        ),
    })
}

/// Whether LBA0 is a plausible FAT12/16/32 superfloppy rather than an MBR.
///
/// A partitionless FAT image ends in `0x55AA` and its boot code can set bytes
/// in the MBR entry area (446..510), so MBR parsing must not run first. The
/// BPB fields are the discriminator: valid bytes-per-sector, a power-of-two
/// sectors-per-cluster, at least one reserved sector, one or two FATs, and a
/// non-zero total sector count.
fn is_fat_superfloppy(sector: &[u8]) -> bool {
    if sector.len() < SECTOR_SIZE || sector[510..512] != MBR_SIGNATURE {
        return false;
    }
    let bytes_per_sector = u16::from_le_bytes([sector[11], sector[12]]);
    if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096) {
        return false;
    }
    let sectors_per_cluster = sector[13];
    if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
        return false;
    }
    let reserved_sectors = u16::from_le_bytes([sector[14], sector[15]]);
    if reserved_sectors == 0 {
        return false;
    }
    if !(1..=2).contains(&sector[16]) {
        return false;
    }
    let total_sectors_16 = u16::from_le_bytes([sector[19], sector[20]]) as u64;
    let total_sectors_32 = read_u32(sector, 32) as u64;
    total_sectors_16 != 0 || total_sectors_32 != 0
}

/// Whether a 512-byte sector is a FAT12/FAT16/FAT32 boot sector.
///
/// Requires both the `0x55AA` boot signature and a `FAT*` filesystem-type
/// label in the BPB area (offset 54 for FAT12/16, offset 82 for FAT32).
fn has_fat_boot_sector_label(sector: &[u8]) -> bool {
    if sector.len() < SECTOR_SIZE || sector[510..512] != MBR_SIGNATURE {
        return false;
    }
    [54usize, 82usize].iter().any(|offset| {
        let label = &sector[*offset..*offset + 8];
        label.starts_with(b"FAT12")
            || label.starts_with(b"FAT16")
            || label.starts_with(b"FAT32")
            || label.starts_with(b"FAT")
    })
}

fn mbr_partition_types(lba0: &[u8]) -> Vec<u8> {
    (0..4)
        .filter_map(|index| {
            let offset = MBR_PARTITION_OFFSET + index * MBR_PARTITION_STRIDE;
            let partition_type = lba0[offset + 4];
            (partition_type != 0).then_some(partition_type)
        })
        .collect()
}

fn format_partition_types(partition_types: &[u8]) -> String {
    partition_types
        .iter()
        .map(|partition_type| format!("0x{partition_type:02X}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn read_exact_at(
    file: &mut File,
    path: &Path,
    offset: u64,
    len: usize,
    what: &str,
) -> Result<Vec<u8>, ChvError> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| probe_failed(path, format!("cannot seek to {what}: {e}")))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)
        .map_err(|e| probe_failed(path, format!("short read of {what}: {e}")))?;
    Ok(buf)
}

/// Best-effort read for optional classification evidence (ext4 magic, a GPT
/// partition's FAT boot sector). An unreadable range is "no evidence", never
/// a probe failure: the required LBA0/GPT metadata reads above already fail
/// closed on truncation.
fn read_optional_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn probe_failed(path: &Path, reason: impl Into<String>) -> ChvError {
    ChvError::BootArtifactProbeFailed {
        reason: format!("{}: {}", path.display(), reason.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VmConfig, VmDiskConfig};
    use chv_errors::ErrorCode;
    use std::path::{Path, PathBuf};

    const LINUX_DATA_GUID: [u8; 16] = [
        0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D,
        0xE4,
    ];
    /// Canonical ESP type GUID, parsed independently of the production
    /// constant so a typo in that constant cannot hide behind the fixture.
    const EXPECTED_ESP_TYPE_GUID: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
    const IMAGE_LEN: usize = 4 * 1024 * 1024;
    const GPT_FIRST_PARTITION_LBA: u64 = 2048;

    /// Parse a canonical GPT GUID string into its on-disk mixed-endian form:
    /// the first three fields are little-endian, the remaining eight bytes
    /// keep network order.
    fn mixed_endian_guid(guid: &str) -> [u8; 16] {
        let hex: String = guid.chars().filter(|ch| *ch != '-').collect();
        assert_eq!(hex.len(), 32, "GUID must have 32 hex digits: {guid}");
        let mut canonical = [0u8; 16];
        for (index, byte) in canonical.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).expect("GUID hex digit");
        }
        [
            canonical[3],
            canonical[2],
            canonical[1],
            canonical[0],
            canonical[5],
            canonical[4],
            canonical[7],
            canonical[6],
            canonical[8],
            canonical[9],
            canonical[10],
            canonical[11],
            canonical[12],
            canonical[13],
            canonical[14],
            canonical[15],
        ]
    }

    fn write_bytes(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).expect("write fixture");
    }

    fn mbr(partition_types: &[u8]) -> Vec<u8> {
        let mut sector = vec![0u8; SECTOR_SIZE];
        for (index, partition_type) in partition_types.iter().enumerate() {
            let offset = MBR_PARTITION_OFFSET + index * MBR_PARTITION_STRIDE;
            sector[offset + 4] = *partition_type;
            if *partition_type == MBR_TYPE_PROTECTIVE {
                sector[offset + 8..offset + 12].copy_from_slice(&1u32.to_le_bytes());
                sector[offset + 12..offset + 16].copy_from_slice(&u32::MAX.to_le_bytes());
            }
        }
        sector[510..512].copy_from_slice(&MBR_SIGNATURE);
        sector
    }

    fn write_mbr_image(path: &Path, partition_types: &[u8]) {
        let mut image = mbr(partition_types);
        image.resize(IMAGE_LEN, 0);
        write_bytes(path, &image);
    }

    fn gpt_entries_with_type(partition_type: [u8; 16]) -> Vec<u8> {
        gpt_entries_with_type_at(partition_type, GPT_FIRST_PARTITION_LBA)
    }

    fn gpt_entries_with_type_at(partition_type: [u8; 16], first_lba: u64) -> Vec<u8> {
        let mut entries = vec![0u8; 128 * 128];
        entries[..16].copy_from_slice(&partition_type);
        // Unique partition GUID (value is irrelevant to the probe).
        entries[16..32].copy_from_slice(&[0x11; 16]);
        entries[32..40].copy_from_slice(&first_lba.to_le_bytes());
        entries[40..48].copy_from_slice(&4095u64.to_le_bytes());
        for (index, unit) in "EFI System Partition".encode_utf16().enumerate() {
            let offset = 56 + index * 2;
            entries[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        }
        entries
    }

    fn gpt_entries(esp: bool) -> Vec<u8> {
        gpt_entries_at(GPT_FIRST_PARTITION_LBA, esp)
    }

    fn gpt_entries_at(first_lba: u64, esp: bool) -> Vec<u8> {
        let partition_type = if esp {
            mixed_endian_guid(EXPECTED_ESP_TYPE_GUID)
        } else {
            LINUX_DATA_GUID
        };
        gpt_entries_with_type_at(partition_type, first_lba)
    }

    fn gpt_header(
        entries_lba: u64,
        num_entries: u32,
        entry_size: u32,
        entries_crc: u32,
    ) -> Vec<u8> {
        gpt_header_with_size(
            entries_lba,
            num_entries,
            entry_size,
            entries_crc,
            SECTOR_SIZE,
            GPT_MIN_HEADER_SIZE,
        )
    }

    fn gpt_header_with_size(
        entries_lba: u64,
        num_entries: u32,
        entry_size: u32,
        entries_crc: u32,
        buffer_len: usize,
        header_size: usize,
    ) -> Vec<u8> {
        let mut header = vec![0u8; buffer_len];
        header[..8].copy_from_slice(GPT_SIGNATURE);
        header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes()); // revision 1.0
        header[12..16].copy_from_slice(&(header_size as u32).to_le_bytes());
        header[24..32].copy_from_slice(&1u64.to_le_bytes()); // current LBA
        header[32..40].copy_from_slice(&(IMAGE_LEN as u64 / SECTOR_SIZE as u64).to_le_bytes());
        header[40..48].copy_from_slice(&34u64.to_le_bytes()); // first usable
        header[48..56].copy_from_slice(&(IMAGE_LEN as u64 / SECTOR_SIZE as u64 - 34).to_le_bytes());
        header[56..72].copy_from_slice(&[0x22; 16]); // disk GUID
        header[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        header[80..84].copy_from_slice(&num_entries.to_le_bytes());
        header[84..88].copy_from_slice(&entry_size.to_le_bytes());
        header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let mut for_crc = header[..header_size].to_vec();
        for_crc[GPT_HEADER_CRC_OFFSET..GPT_HEADER_CRC_OFFSET + 4].fill(0);
        let crc = crc32fast::hash(&for_crc);
        header[GPT_HEADER_CRC_OFFSET..GPT_HEADER_CRC_OFFSET + 4]
            .copy_from_slice(&crc.to_le_bytes());
        header
    }

    fn write_gpt_image(path: &Path, esp: bool) {
        let entries = gpt_entries(esp);
        let entries_crc = crc32fast::hash(&entries);
        let header = gpt_header(2, 128, 128, entries_crc);
        let mut image = mbr(&[MBR_TYPE_PROTECTIVE]);
        image.extend(header);
        image.extend(entries);
        image.resize(IMAGE_LEN, 0);
        write_bytes(path, &image);
    }

    /// A 4Kn GPT: the header is at LBA1 (byte 4096) and entry LBAs scale by
    /// 4096. The header itself uses the full 4096-byte logical block.
    fn write_gpt_4kn_image(path: &Path, esp: bool) {
        let entries = gpt_entries_at(6, esp);
        let entries_crc = crc32fast::hash(&entries);
        let header = gpt_header_with_size(
            2,
            128,
            128,
            entries_crc,
            GPT_4KN_SECTOR_SIZE,
            GPT_4KN_SECTOR_SIZE,
        );
        let mut image = mbr(&[MBR_TYPE_PROTECTIVE]);
        image.resize(GPT_4KN_SECTOR_SIZE, 0);
        image.extend(header);
        image.resize(2 * GPT_4KN_SECTOR_SIZE, 0);
        image.extend(entries);
        image.resize(IMAGE_LEN, 0);
        write_bytes(path, &image);
    }

    fn write_corrupt_gpt(path: &Path) {
        let mut image = mbr(&[MBR_TYPE_PROTECTIVE]);
        image.resize(IMAGE_LEN, 0); // no valid EFI PART header at LBA1
        write_bytes(path, &image);
    }

    fn fat32_boot_sector() -> Vec<u8> {
        let mut sector = vec![0u8; SECTOR_SIZE];
        sector[0] = 0xEB;
        sector[1] = 0x3C;
        sector[2] = 0x90;
        sector[3..11].copy_from_slice(b"MSDOS5.0");
        sector[11..13].copy_from_slice(&512u16.to_le_bytes());
        sector[13] = 8;
        sector[14..16].copy_from_slice(&32u16.to_le_bytes());
        sector[16] = 2;
        sector[21] = 0xF8;
        sector[32..36].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        sector[82..90].copy_from_slice(b"FAT32   ");
        sector[510..512].copy_from_slice(&MBR_SIGNATURE);
        sector
    }

    /// A partitionless FAT32 superfloppy whose boot code sets bytes in the
    /// MBR entry area (including 0x83 at offset 450), the shape a naive MBR
    /// parser misclassifies as a non-ESP Linux disk.
    fn write_fat_superfloppy(path: &Path) {
        let mut image = fat32_boot_sector();
        image[446..510].fill(0x90);
        image[450] = 0x83;
        image.resize(IMAGE_LEN, 0);
        write_bytes(path, &image);
    }

    /// A GPT with one non-ESP Linux-data partition whose first sector is a
    /// FAT32 boot sector (the removable-media shape edk2 may still boot).
    fn write_gpt_fat_image(path: &Path) {
        let entries = gpt_entries(false);
        let entries_crc = crc32fast::hash(&entries);
        let header = gpt_header(2, 128, 128, entries_crc);
        let mut image = mbr(&[MBR_TYPE_PROTECTIVE]);
        image.extend(header);
        image.extend(entries);
        image.resize(IMAGE_LEN, 0);

        let boot_sector = fat32_boot_sector();
        let offset = GPT_FIRST_PARTITION_LBA as usize * SECTOR_SIZE;
        image[offset..offset + SECTOR_SIZE].copy_from_slice(&boot_sector);
        write_bytes(path, &image);
    }

    fn write_partitionless_ext4(path: &Path) {
        let mut image = vec![0u8; 4096];
        // ext4 superblock magic 0xEF53 at superblock offset 0x38 (byte 1080).
        image[1024 + 0x38..1024 + 0x38 + 2].copy_from_slice(&0xEF53u16.to_le_bytes());
        write_bytes(path, &image);
    }

    fn write_partitionless_unknown(path: &Path) {
        write_bytes(path, &vec![0u8; 4096]);
    }

    fn write_qcow2(path: &Path) {
        let mut image = vec![0u8; SECTOR_SIZE];
        image[..4].copy_from_slice(QCOW2_MAGIC);
        write_bytes(path, &image);
    }

    fn disk(path: PathBuf, image_type: Option<&str>) -> VmDiskConfig {
        VmDiskConfig {
            path,
            read_only: false,
            id: None,
            serial: None,
            image_type: image_type.map(str::to_string),
            direct: false,
            qos: None,
        }
    }

    fn vm_config(firmware_path: Option<PathBuf>, disks: Vec<VmDiskConfig>) -> VmConfig {
        VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-boot-preflight".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path,
            disks,
            nics: Vec::new(),
            api_socket_path: PathBuf::from("/tmp/chv/vms/vm-boot-preflight/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,
            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        }
    }

    #[test]
    fn gpt_with_esp_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpt-esp.img");
        write_gpt_image(&path, true);

        assert_eq!(
            inspect_boot_disk(&path, None).unwrap(),
            EspVerdict::EspFound
        );
    }

    /// The ESP type GUID alone must be accepted even when the partition's
    /// first sector has no FAT BPB label. The fixture type GUID is parsed
    /// from the canonical string, independent of the production constant.
    #[test]
    fn gpt_esp_type_guid_alone_is_found_without_fat_label() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpt-esp-no-fat-bpb.img");
        let entries = gpt_entries_with_type(mixed_endian_guid(EXPECTED_ESP_TYPE_GUID));
        let entries_crc = crc32fast::hash(&entries);
        let header = gpt_header(2, 128, 128, entries_crc);
        let mut image = mbr(&[MBR_TYPE_PROTECTIVE]);
        image.extend(header);
        image.extend(entries);
        image.resize(IMAGE_LEN, 0);

        let offset = GPT_FIRST_PARTITION_LBA as usize * SECTOR_SIZE;
        assert!(
            !has_fat_boot_sector_label(&image[offset..offset + SECTOR_SIZE]),
            "fixture must not carry a FAT label so only the type GUID can match"
        );
        write_bytes(&path, &image);

        assert_eq!(
            inspect_boot_disk(&path, None).unwrap(),
            EspVerdict::EspFound
        );
    }

    #[test]
    fn gpt_4kn_with_a_4096_byte_header_and_esp_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpt-4kn-esp.img");
        write_gpt_4kn_image(&path, true);

        assert_eq!(
            inspect_boot_disk(&path, None).unwrap(),
            EspVerdict::EspFound
        );
    }

    #[test]
    fn fat_superfloppy_is_not_misread_as_mbr() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fat-superfloppy.img");
        write_fat_superfloppy(&path);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(
            matches!(verdict, EspVerdict::NotApplicable { .. }),
            "a partitionless FAT superfloppy must stay indeterminate: {verdict:?}"
        );

        let config = vm_config(Some(PathBuf::from("/firmware.fd")), vec![disk(path, None)]);
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn gpt_without_esp_is_definitive_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpt-no-esp.img");
        write_gpt_image(&path, false);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(matches!(verdict, EspVerdict::NoEsp { .. }), "{verdict:?}");
    }

    #[test]
    fn mbr_esp_partition_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mbr-esp.img");
        write_mbr_image(&path, &[MBR_TYPE_ESP]);

        assert_eq!(
            inspect_boot_disk(&path, None).unwrap(),
            EspVerdict::EspFound
        );
    }

    #[test]
    fn mbr_ext4_only_is_definitive_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mbr-ext4.img");
        write_mbr_image(&path, &[0x83]);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(matches!(verdict, EspVerdict::NoEsp { .. }), "{verdict:?}");
    }

    #[test]
    fn mbr_fat_is_indeterminate_not_a_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mbr-fat.img");
        write_mbr_image(&path, &[0x0C]);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(
            matches!(verdict, EspVerdict::NotApplicable { .. }),
            "{verdict:?}"
        );
    }

    #[test]
    fn protective_mbr_with_corrupt_gpt_is_a_probe_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpt-corrupt.img");
        let mut image = mbr(&[MBR_TYPE_PROTECTIVE]);
        image.resize(IMAGE_LEN, 0); // no valid EFI PART header at LBA1
        write_bytes(&path, &image);

        let err = inspect_boot_disk(&path, None).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_PROBE_FAILED);
        assert!(matches!(err, ChvError::BootArtifactProbeFailed { .. }));
    }

    #[test]
    fn partitionless_ext4_is_definitive_no_esp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ext4.img");
        write_partitionless_ext4(&path);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(matches!(verdict, EspVerdict::NoEsp { .. }), "{verdict:?}");

        let config = vm_config(Some(PathBuf::from("/firmware.fd")), vec![disk(path, None)]);
        let err = validate_firmware_boot_target(&config).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_MISSING_ESP);
    }

    #[test]
    fn partitionless_zeroed_image_is_indeterminate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeroed.img");
        write_partitionless_unknown(&path);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(
            matches!(verdict, EspVerdict::NotApplicable { .. }),
            "{verdict:?}"
        );
    }

    #[test]
    fn gpt_fat_basic_data_partition_is_indeterminate_not_no_esp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpt-fat.img");
        write_gpt_fat_image(&path);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert!(
            matches!(verdict, EspVerdict::NotApplicable { .. }),
            "{verdict:?}"
        );

        let config = vm_config(Some(PathBuf::from("/firmware.fd")), vec![disk(path, None)]);
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn qcow2_magic_is_not_inspected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("root.qcow2");
        write_qcow2(&path);

        let verdict = inspect_boot_disk(&path, None).unwrap();
        assert_eq!(
            verdict,
            EspVerdict::NotApplicable {
                detail: "qcow2 image not inspected".to_string()
            }
        );
        assert_eq!(
            inspect_boot_disk(&path, Some("QCOW2")).unwrap(),
            EspVerdict::NotApplicable {
                detail: "qcow2 image not inspected".to_string()
            }
        );
    }

    #[test]
    fn declared_non_raw_is_indeterminate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("root.img");
        write_mbr_image(&path, &[0x83]);

        let verdict = inspect_boot_disk(&path, Some("vhdx")).unwrap();
        assert!(
            matches!(verdict, EspVerdict::NotApplicable { .. }),
            "{verdict:?}"
        );
    }

    #[test]
    fn truncated_and_empty_images_are_probe_failures() {
        let dir = tempfile::tempdir().unwrap();
        let truncated = dir.path().join("truncated.img");
        write_bytes(&truncated, &[0u8; 100]);
        let empty = dir.path().join("empty.img");
        write_bytes(&empty, &[]);

        for path in [&truncated, &empty] {
            let err = inspect_boot_disk(path, None).unwrap_err();
            assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_PROBE_FAILED);
        }
    }

    #[test]
    fn unreadable_path_is_a_probe_failure() {
        let dir = tempfile::tempdir().unwrap();
        let err = inspect_boot_disk(&dir.path().join("missing.img"), None).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_PROBE_FAILED);
    }

    #[test]
    fn direct_kernel_boot_is_not_inspected() {
        let config = vm_config(None, vec![disk(PathBuf::from("/missing.img"), None)]);
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn firmware_boot_accepts_any_disk_with_an_esp() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data.img");
        let boot = dir.path().join("boot.img");
        write_mbr_image(&data, &[0x83]);
        write_gpt_image(&boot, true);

        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(data, None), disk(boot, None)],
        );
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn firmware_boot_esp_wins_over_a_corrupt_gpt_in_both_disk_orders() {
        let dir = tempfile::tempdir().unwrap();
        let esp = dir.path().join("esp.img");
        let corrupt = dir.path().join("corrupt-gpt.img");
        write_gpt_image(&esp, true);
        write_corrupt_gpt(&corrupt);

        for esp_first in [true, false] {
            let disks = if esp_first {
                vec![disk(esp.clone(), None), disk(corrupt.clone(), None)]
            } else {
                vec![disk(corrupt.clone(), None), disk(esp.clone(), None)]
            };
            let config = vm_config(Some(PathBuf::from("/firmware.fd")), disks);
            validate_firmware_boot_target(&config).unwrap_or_else(|error| {
                panic!("an ESP must win over another disk's probe error ({esp_first}): {error}")
            });
        }
    }

    #[test]
    fn firmware_boot_esp_wins_over_a_missing_disk_in_both_disk_orders() {
        let dir = tempfile::tempdir().unwrap();
        let esp = dir.path().join("esp.img");
        let missing = dir.path().join("missing.img");
        write_gpt_image(&esp, true);

        for esp_first in [true, false] {
            let disks = if esp_first {
                vec![disk(esp.clone(), None), disk(missing.clone(), None)]
            } else {
                vec![disk(missing.clone(), None), disk(esp.clone(), None)]
            };
            let config = vm_config(Some(PathBuf::from("/firmware.fd")), disks);
            validate_firmware_boot_target(&config).unwrap_or_else(|error| {
                panic!("an ESP must win over another disk's probe error ({esp_first}): {error}")
            });
        }
    }

    #[test]
    fn firmware_boot_rejects_a_definitive_no_esp_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root.img");
        write_mbr_image(&root, &[0x83]);

        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(root.clone(), None)],
        );
        let err = validate_firmware_boot_target(&config).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_MISSING_ESP);
        match err {
            ChvError::BootArtifactMissingEsp { detail } => {
                assert!(detail.contains(&root.display().to_string()), "{detail}");
            }
            other => panic!("expected BootArtifactMissingEsp, got {other:?}"),
        }
    }

    #[test]
    fn firmware_boot_accepts_an_indeterminate_only_target_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("zeroed.img");
        write_partitionless_unknown(&root);

        let config = vm_config(Some(PathBuf::from("/firmware.fd")), vec![disk(root, None)]);
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn firmware_boot_fails_closed_on_a_probe_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.img");

        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(missing, None)],
        );
        let err = validate_firmware_boot_target(&config).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_PROBE_FAILED);
    }

    #[test]
    fn firmware_boot_accepts_uninspected_boot_disk_with_a_no_esp_data_disk() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data.img");
        write_mbr_image(&data, &[0x83]);

        // qcow2 boot disk detected by magic, plus a raw ext4-only data disk.
        let qcow_boot = dir.path().join("root.qcow2");
        write_qcow2(&qcow_boot);
        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(qcow_boot, None), disk(data.clone(), None)],
        );
        validate_firmware_boot_target(&config).unwrap();

        // Same policy when qcow2 is declared rather than magic-detected.
        let declared_boot = dir.path().join("root-declared.img");
        write_mbr_image(&declared_boot, &[0x83]);
        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(declared_boot, Some("qcow2")), disk(data, None)],
        );
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn firmware_boot_accepts_no_esp_alongside_indeterminate_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root.img");
        let data = dir.path().join("data.qcow2");
        write_mbr_image(&root, &[0x83]);
        write_qcow2(&data);

        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(root, None), disk(data, None)],
        );
        validate_firmware_boot_target(&config).unwrap();
    }

    #[test]
    fn firmware_boot_rejects_only_when_every_disk_is_definitive_no_esp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root.img");
        let data = dir.path().join("data.img");
        write_mbr_image(&root, &[0x83]);
        write_mbr_image(&data, &[0x83]);

        let config = vm_config(
            Some(PathBuf::from("/firmware.fd")),
            vec![disk(root, None), disk(data, None)],
        );
        let err = validate_firmware_boot_target(&config).unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::BOOT_ARTIFACT_MISSING_ESP);
    }
}
