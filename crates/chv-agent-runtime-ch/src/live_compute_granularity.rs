//! #1204 B4.3 QP-2 internal measured guest memory block-size validation.
//!
//! This module is an internal, default-off qualification seam. It validates an
//! explicitly measured guest memory block size captured from
//! `/sys/devices/system/memory/block_size_bytes` and rejects unaligned live
//! memory targets instead of rounding them.
//!
//! Supplying or validating a measured block size does **not** prove guest
//! online behavior, enable a capability, or advertise support; guest-online
//! evidence remains a separate B4.3 qualification requirement.

use chv_errors::ChvError;

/// Stable internal refusal code for an unaligned live memory target.
pub const LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED: &str =
    "LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED";

fn granularity_unproven(reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: cellhv_core_types::LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN.to_string(),
        reason: reason.into(),
    }
}

/// A validated, explicitly measured guest memory block size in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredMemoryBlockSize(u64);

impl MeasuredMemoryBlockSize {
    /// Validate an explicitly measured block size.
    ///
    /// Missing (zero), zero, or non-power-of-two measurements fail closed with
    /// the existing `LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN` refusal.
    pub fn new(block_size_bytes: u64) -> Result<Self, ChvError> {
        if block_size_bytes == 0 || !block_size_bytes.is_power_of_two() {
            return Err(granularity_unproven(format!(
                "measured guest memory block size {block_size_bytes} bytes is missing, zero, or not a power of two; live compute growth granularity is unproven"
            )));
        }
        Ok(Self(block_size_bytes))
    }

    /// Parse the hexadecimal contents of the guest's
    /// `/sys/devices/system/memory/block_size_bytes` sysfs attribute.
    ///
    /// The sysfs attribute is conventionally hexadecimal without a `0x`
    /// prefix (for example `8000000` for 128 MiB). Surrounding whitespace is
    /// trimmed; corrupted, empty, zero, or non-power-of-two values fail closed
    /// with the existing granularity-unproven refusal.
    pub fn parse_sysfs_bytes(raw: &str) -> Result<Self, ChvError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(granularity_unproven(
                "measured guest memory block size is missing; live compute growth granularity is unproven",
            ));
        }
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .unwrap_or(trimmed);
        if hex.is_empty() || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(granularity_unproven(format!(
                "measured guest memory block size {trimmed:?} is not valid sysfs hexadecimal; live compute growth granularity is unproven"
            )));
        }
        let parsed = u64::from_str_radix(hex, 16).map_err(|_| {
            granularity_unproven(format!(
                "measured guest memory block size {trimmed:?} is out of range; live compute growth granularity is unproven"
            ))
        })?;
        Self::new(parsed)
    }

    /// The validated block size in bytes.
    pub fn bytes(self) -> u64 {
        self.0
    }
}

/// Reject an unaligned live memory target before any progress or VMM side
/// effect. The target is never rounded.
pub fn validate_live_memory_alignment(
    target_memory_bytes: u64,
    block_size: MeasuredMemoryBlockSize,
) -> Result<(), ChvError> {
    if !target_memory_bytes.is_multiple_of(block_size.bytes()) {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED.to_string(),
            reason: format!(
                "live memory target {target_memory_bytes} bytes is not aligned to the measured guest memory block size {} bytes; refusing to round",
                block_size.bytes()
            ),
        });
    }
    Ok(())
}
