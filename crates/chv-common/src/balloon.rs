//! Per-VM virtio-balloon / memory reclaim vocabulary shared across the
//! control plane, Core carriers, and the Cloud Hypervisor runtime (#1254).
//!
//! The balloon is strictly opt-in per VM: `Option<BalloonConfig>::None`
//! (absent in every legacy carrier) attaches no device and leaves the
//! historical create payload byte-identical. When present, Cloud Hypervisor
//! receives the exact `balloon` object (`size`, `deflate_on_oom`,
//! `free_page_reporting`). This is a reclaim/cooperation device only; it does
//! not create memory overcommit accounting or promises about guest RSS.

use serde::{Deserialize, Serialize};

const fn default_true() -> bool {
    true
}

/// Per-VM virtio-balloon configuration.
///
/// `size_bytes` is the current target balloon size (bytes reclaimed from the
/// guest). `deflate_on_oom` asks the guest to return memory when the host is
/// under pressure; `free_page_reporting` enables guest free-page reporting.
/// `enabled` must be `true` when present: the opt-out representation is
/// `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BalloonConfig {
    /// Must be `true`; `None` is the opt-out form and `Some(enabled: false)`
    /// is refused as a confusing double negative.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Target balloon size in bytes. Defaults to `0` (device present,
    /// nothing reclaimed). Must be strictly less than the VM's configured
    /// memory (Cloud Hypervisor rejects `size >= RAM`).
    #[serde(default)]
    pub size_bytes: u64,
    /// Ask the guest to deflate the balloon when host memory is tight.
    #[serde(default = "default_true")]
    pub deflate_on_oom: bool,
    /// Enable virtio-balloon free page reporting.
    #[serde(default = "default_true")]
    pub free_page_reporting: bool,
}

impl Default for BalloonConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            size_bytes: 0,
            deflate_on_oom: true,
            free_page_reporting: true,
        }
    }
}

impl BalloonConfig {
    /// Normalize an optional configuration. Unlike disk QoS, an explicit
    /// all-default configuration is meaningful (it enables the device with
    /// size 0); only absence means "no balloon". No value is collapsed to
    /// `None`.
    pub fn normalize_option(config: Option<Self>) -> Option<Self> {
        config
    }

    /// Validate coherent, bounded balloon values independent of VM memory.
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Err(
                "balloon.enabled cannot be false — omit balloon entirely to opt out \
                 (the device is strictly opt-in)"
                    .to_string(),
            );
        }
        if self.size_bytes > i64::MAX as u64 {
            return Err(format!(
                "balloon.size_bytes ({}) exceeds the signed 64-bit integer bound",
                self.size_bytes
            ));
        }
        Ok(())
    }

    /// Validate the configuration against the VM's configured memory. The
    /// target must be strictly less than RAM (Cloud Hypervisor refuses
    /// `size >= memory`) and zero is accepted only with positive VM memory.
    pub fn validate_for_memory(&self, memory_bytes: u64) -> Result<(), String> {
        self.validate()?;
        if memory_bytes == 0 {
            return Err("balloon requires positive VM memory_bytes".to_string());
        }
        if self.size_bytes >= memory_bytes {
            return Err(format!(
                "balloon.size_bytes ({}) must be less than VM memory_bytes ({})",
                self.size_bytes, memory_bytes
            ));
        }
        Ok(())
    }

    /// Validate and normalize an optional raw carrier value.
    ///
    /// Absent stays `None` (no device). Present must be coherent and, when
    /// `memory_bytes` is known, bounded against the VM memory.
    pub fn validated_option(
        config: Option<Self>,
        memory_bytes: Option<u64>,
    ) -> Result<Option<Self>, String> {
        match Self::normalize_option(config) {
            Some(config) => {
                match memory_bytes {
                    Some(memory_bytes) => config.validate_for_memory(memory_bytes)?,
                    None => config.validate()?,
                }
                Ok(Some(config))
            }
            None => Ok(None),
        }
    }

    /// Convert configured balloon settings to the exact Cloud Hypervisor
    /// `balloon` create payload / `vm-config.json` object.
    pub fn to_ch_json(&self) -> Result<serde_json::Value, String> {
        self.validate()?;
        Ok(serde_json::json!({
            "size": self.size_bytes,
            "deflate_on_oom": self.deflate_on_oom,
            "free_page_reporting": self.free_page_reporting,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_reclaim_only_with_size_zero() {
        let config = BalloonConfig::default();
        assert!(config.enabled);
        assert_eq!(config.size_bytes, 0);
        assert!(config.deflate_on_oom);
        assert!(config.free_page_reporting);
        assert_eq!(config.validate().unwrap(), ());
        assert_eq!(config.validate_for_memory(512 * 1024 * 1024).unwrap(), ());
        assert_eq!(
            config.to_ch_json().unwrap(),
            json!({
                "size": 0u64,
                "deflate_on_oom": true,
                "free_page_reporting": true
            })
        );
    }

    #[test]
    fn explicit_defaults_deserialize_and_stay_present() {
        let config: BalloonConfig = serde_json::from_value(json!({})).unwrap();
        assert_eq!(config, BalloonConfig::default());
        assert!(BalloonConfig::normalize_option(Some(config)).is_some());
    }

    #[test]
    fn disabled_stray_fields_and_bounds_are_refused() {
        let disabled = BalloonConfig {
            enabled: false,
            ..BalloonConfig::default()
        };
        assert!(disabled.validate().unwrap_err().contains("enabled"));
        assert!(serde_json::from_value::<BalloonConfig>(json!({
            "enabled": true,
            "size_bytes": 0,
            "mystery": 1
        }))
        .is_err());
        let too_large = BalloonConfig {
            size_bytes: i64::MAX as u64 + 1,
            ..BalloonConfig::default()
        };
        assert!(too_large.validate().unwrap_err().contains("64-bit"));
        let at_ram = BalloonConfig {
            size_bytes: 1024,
            ..BalloonConfig::default()
        };
        assert!(at_ram.validate_for_memory(1024).is_err());
        assert!(at_ram.validate_for_memory(1025).is_ok());
    }

    #[test]
    fn absent_stays_none_while_present_is_kept() {
        assert_eq!(
            BalloonConfig::validated_option(None, Some(1024)).unwrap(),
            None
        );
        let explicit = BalloonConfig::default();
        assert_eq!(
            BalloonConfig::validated_option(Some(explicit), Some(1024)).unwrap(),
            Some(explicit)
        );
    }
}
