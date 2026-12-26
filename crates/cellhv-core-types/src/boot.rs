//! ADR-022 / CHV VM boot contract v1 domain model.
//!
//! This module is pure: it validates durable boot identity and never performs
//! filesystem I/O. Artifact materialization and local resolution live in the
//! node runtime crate.

use crate::{require_non_empty, ChvError};
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// Maximum accepted direct-kernel command line length in bytes.
pub const MAX_BOOT_CMDLINE_BYTES: usize = 4096;

/// Maximum accepted kernel-release string length in bytes.
pub const MAX_KERNEL_RELEASE_BYTES: usize = 256;

use chv_common::BootMode;

/// v1 boot artifact media types (contract §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BootArtifactMediaType {
    #[serde(rename = "application/vnd.chv.boot.firmware")]
    Firmware,
    #[serde(rename = "application/vnd.chv.boot.kernel")]
    Kernel,
    #[serde(rename = "application/vnd.chv.boot.initramfs")]
    Initramfs,
    #[serde(rename = "application/vnd.chv.boot-set+json")]
    BootSet,
}

impl BootArtifactMediaType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Firmware => "application/vnd.chv.boot.firmware",
            Self::Kernel => "application/vnd.chv.boot.kernel",
            Self::Initramfs => "application/vnd.chv.boot.initramfs",
            Self::BootSet => "application/vnd.chv.boot-set+json",
        }
    }
}

/// True when `value` is a canonical `sha256:<64 lowercase hex>` digest.
pub fn is_valid_sha256_digest(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Validate and lowercase-check a `sha256:<64 hex>` digest.
pub fn validate_sha256_digest(field: &str, value: &str) -> Result<(), ChvError> {
    if !is_valid_sha256_digest(value) {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must be sha256:<64 lowercase hex>".to_string(),
        });
    }
    Ok(())
}

fn validate_architecture(field: &str, value: &str) -> Result<(), ChvError> {
    require_non_empty(field, value)?;
    if value.len() > 64 || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must be a bounded architecture token without whitespace or control characters"
                .to_string(),
        });
    }
    Ok(())
}

/// Validate a bounded kernel-release token (contract §5).
pub fn validate_boot_kernel_release(value: &str) -> Result<(), ChvError> {
    require_non_empty("boot_set_manifest.kernel_release", value)?;
    if value.len() > MAX_KERNEL_RELEASE_BYTES || value.chars().any(|c| c.is_control()) {
        return Err(ChvError::InvalidArgument {
            field: "boot_set_manifest.kernel_release".to_string(),
            reason: "must be a bounded string without control characters".to_string(),
        });
    }
    Ok(())
}

/// Validate a direct-kernel command line (contract §7).
pub fn validate_boot_cmdline(field: &str, value: &str) -> Result<(), ChvError> {
    if value.trim().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not be empty after trimming".to_string(),
        });
    }
    if value.len() > MAX_BOOT_CMDLINE_BYTES {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: format!("must be at most {MAX_BOOT_CMDLINE_BYTES} bytes"),
        });
    }
    if value.chars().any(|c| c.is_control()) {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not contain control characters".to_string(),
        });
    }
    Ok(())
}

/// A v1 immutable boot artifact reference (contract §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootArtifactRef {
    pub digest: String,
    pub size_bytes: u64,
    pub media_type: BootArtifactMediaType,
    pub architecture: String,
}

impl BootArtifactRef {
    pub fn validate(&self, field: &str, expected: BootArtifactMediaType) -> Result<(), ChvError> {
        validate_sha256_digest(&format!("{field}.digest"), &self.digest)?;
        if self.size_bytes == 0 {
            return Err(ChvError::InvalidArgument {
                field: format!("{field}.size_bytes"),
                reason: "must be greater than zero".to_string(),
            });
        }
        if self.media_type != expected {
            return Err(ChvError::InvalidArgument {
                field: format!("{field}.media_type"),
                reason: format!(
                    "expected {}, got {}",
                    expected.as_str(),
                    self.media_type.as_str()
                ),
            });
        }
        validate_architecture(&format!("{field}.architecture"), &self.architecture)
    }

    /// Hex digest without the `sha256:` prefix.
    pub fn digest_hex(&self) -> Option<&str> {
        self.digest.strip_prefix("sha256:")
    }
}

/// A content-addressed boot-artifact-set reference (contract §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootArtifactSetRef {
    pub digest: String,
}

impl BootArtifactSetRef {
    pub fn new(digest: impl Into<String>) -> Result<Self, ChvError> {
        let value = Self {
            digest: digest.into(),
        };
        value.validate()?;
        Ok(value)
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        validate_sha256_digest("boot_set.digest", &self.digest)
    }
}

/// Canonical direct-kernel boot artifact set manifest (contract §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootArtifactSetManifest {
    pub version: u32,
    pub architecture: String,
    pub kernel_release: String,
    pub source_image_digest: String,
    pub kernel: BootArtifactRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initramfs: Option<BootArtifactRef>,
}

impl BootArtifactSetManifest {
    pub fn validate(&self) -> Result<(), ChvError> {
        if self.version != 1 {
            return Err(ChvError::InvalidArgument {
                field: "boot_set_manifest.version".to_string(),
                reason: format!("unsupported version {}; expected 1", self.version),
            });
        }
        validate_architecture("boot_set_manifest.architecture", &self.architecture)?;
        validate_boot_kernel_release(&self.kernel_release)?;
        validate_sha256_digest(
            "boot_set_manifest.source_image_digest",
            &self.source_image_digest,
        )?;
        self.kernel
            .validate("boot_set_manifest.kernel", BootArtifactMediaType::Kernel)?;
        if self.kernel.architecture != self.architecture {
            return Err(ChvError::InvalidArgument {
                field: "boot_set_manifest.kernel.architecture".to_string(),
                reason: format!(
                    "architecture '{}' does not match boot set '{}'",
                    self.kernel.architecture, self.architecture
                ),
            });
        }
        if let Some(initramfs) = &self.initramfs {
            initramfs.validate(
                "boot_set_manifest.initramfs",
                BootArtifactMediaType::Initramfs,
            )?;
            if initramfs.architecture != self.architecture {
                return Err(ChvError::InvalidArgument {
                    field: "boot_set_manifest.initramfs.architecture".to_string(),
                    reason: format!(
                        "architecture '{}' does not match boot set '{}'",
                        initramfs.architecture, self.architecture
                    ),
                });
            }
        }
        Ok(())
    }

    /// Canonical manifest bytes used for content addressing.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, ChvError> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|error| ChvError::InvalidArgument {
            field: "boot_set_manifest".to_string(),
            reason: format!("failed to canonicalize boot set manifest: {error}"),
        })
    }

    /// SHA-256 digest of the canonical manifest bytes.
    pub fn digest(&self) -> Result<String, ChvError> {
        let bytes = self.canonical_bytes()?;
        Ok(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))))
    }

    /// Content-addressed reference for this manifest.
    pub fn reference(&self) -> Result<BootArtifactSetRef, ChvError> {
        Ok(BootArtifactSetRef {
            digest: self.digest()?,
        })
    }

    /// Verify that `reference` names this exact manifest.
    pub fn verify_reference(&self, reference: &BootArtifactSetRef) -> Result<(), ChvError> {
        reference.validate()?;
        let actual = self.digest()?;
        if actual != reference.digest {
            return Err(ChvError::Precondition {
                code: "BOOT_ARTIFACT_DIGEST_MISMATCH".to_string(),
                reason: "boot artifact set manifest digest does not match the referenced digest"
                    .to_string(),
            });
        }
        Ok(())
    }
}

/// v1 VM boot specification (contract §6 and §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmBootSpecV1 {
    Firmware {
        firmware: BootArtifactRef,
    },
    DirectKernel {
        boot_set: BootArtifactSetRef,
        cmdline: String,
    },
}

impl VmBootSpecV1 {
    pub fn mode(&self) -> BootMode {
        match self {
            Self::Firmware { .. } => BootMode::Firmware,
            Self::DirectKernel { .. } => BootMode::DirectKernel,
        }
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        match self {
            Self::Firmware { firmware } => {
                firmware.validate("boot.firmware", BootArtifactMediaType::Firmware)
            }
            Self::DirectKernel { boot_set, cmdline } => {
                boot_set.validate()?;
                validate_boot_cmdline("boot.cmdline", cmdline)
            }
        }
    }

    fn to_json_value(&self) -> Result<serde_json::Value, ChvError> {
        self.validate()?;
        match self {
            Self::Firmware { firmware } => Ok(serde_json::json!({
                "version": 1,
                "mode": "firmware",
                "firmware": firmware,
            })),
            Self::DirectKernel { boot_set, cmdline } => Ok(serde_json::json!({
                "version": 1,
                "mode": "direct_kernel",
                "boot_set": boot_set,
                "cmdline": cmdline,
            })),
        }
    }
}

impl Serialize for VmBootSpecV1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = self.to_json_value().map_err(S::Error::custom)?;
        value.serialize(serializer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVmBootSpecV1 {
    version: u32,
    mode: String,
    firmware: Option<serde_json::Value>,
    boot_set: Option<serde_json::Value>,
    cmdline: Option<serde_json::Value>,
    // Legacy keys are parsed only to produce an explicit mixed-mode refusal.
    #[serde(default)]
    kernel: Option<serde_json::Value>,
    #[serde(default)]
    initial_disk: Option<serde_json::Value>,
}

impl VmBootSpecV1 {
    fn from_raw(raw: RawVmBootSpecV1) -> Result<Self, ChvError> {
        if raw.version != 1 {
            return Err(ChvError::InvalidArgument {
                field: "boot.version".to_string(),
                reason: format!(
                    "unsupported boot contract version {}; expected 1",
                    raw.version
                ),
            });
        }
        if raw.kernel.is_some() || raw.initial_disk.is_some() {
            return Err(ChvError::InvalidArgument {
                field: "boot".to_string(),
                reason: "v1 boot shape must not carry legacy kernel/initial_disk fields"
                    .to_string(),
            });
        }
        match raw.mode.as_str() {
            "firmware" => {
                if raw.boot_set.is_some() || raw.cmdline.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot".to_string(),
                        reason: "firmware boot forbids boot_set and cmdline".to_string(),
                    });
                }
                let firmware_value = raw.firmware.ok_or_else(|| ChvError::InvalidArgument {
                    field: "boot.firmware".to_string(),
                    reason: "firmware boot requires firmware".to_string(),
                })?;
                if firmware_value.is_null() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot.firmware".to_string(),
                        reason: "firmware boot requires firmware".to_string(),
                    });
                }
                let firmware: BootArtifactRef =
                    serde_json::from_value(firmware_value).map_err(|error| {
                        ChvError::InvalidArgument {
                            field: "boot.firmware".to_string(),
                            reason: error.to_string(),
                        }
                    })?;
                let value = Self::Firmware { firmware };
                value.validate()?;
                Ok(value)
            }
            "direct_kernel" => {
                if raw.firmware.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot.firmware".to_string(),
                        reason: "direct_kernel boot forbids firmware".to_string(),
                    });
                }
                let boot_set_value = raw.boot_set.ok_or_else(|| ChvError::InvalidArgument {
                    field: "boot.boot_set".to_string(),
                    reason: "direct_kernel boot requires boot_set".to_string(),
                })?;
                if boot_set_value.is_null() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot.boot_set".to_string(),
                        reason: "direct_kernel boot requires boot_set".to_string(),
                    });
                }
                let boot_set: BootArtifactSetRef =
                    serde_json::from_value(boot_set_value).map_err(|error| {
                        ChvError::InvalidArgument {
                            field: "boot.boot_set".to_string(),
                            reason: error.to_string(),
                        }
                    })?;
                let cmdline_value = raw.cmdline.ok_or_else(|| ChvError::InvalidArgument {
                    field: "boot.cmdline".to_string(),
                    reason: "direct_kernel boot requires cmdline".to_string(),
                })?;
                let cmdline = cmdline_value
                    .as_str()
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "boot.cmdline".to_string(),
                        reason: "must be a string".to_string(),
                    })?
                    .to_string();
                let value = Self::DirectKernel { boot_set, cmdline };
                value.validate()?;
                Ok(value)
            }
            other => Err(ChvError::InvalidArgument {
                field: "boot.mode".to_string(),
                reason: format!("unknown boot mode {other:?}; expected firmware or direct_kernel"),
            }),
        }
    }
}

impl<'de> Deserialize<'de> for VmBootSpecV1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawVmBootSpecV1::deserialize(deserializer)?;
        Self::from_raw(raw).map_err(D::Error::custom)
    }
}

/// Durable VM boot specification.
///
/// The legacy path-based fields are retained for compatibility reads and for
/// the unchanged legacy firmware transition path. New direct-kernel writes use
/// `v1` and serialize the tagged v1 shape; legacy values serialize their exact
/// historical shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootSpec {
    pub kernel: String,
    pub firmware: Option<String>,
    pub initial_disk: Option<String>,
    pub v1: Option<VmBootSpecV1>,
}

impl BootSpec {
    pub fn new(kernel: impl Into<String>) -> Result<Self, ChvError> {
        let kernel = kernel.into();
        require_non_empty("boot.kernel", &kernel)?;
        Ok(Self {
            kernel,
            firmware: None,
            initial_disk: None,
            v1: None,
        })
    }

    /// Construct a v1 direct-kernel boot specification.
    pub fn direct_kernel(
        boot_set: BootArtifactSetRef,
        cmdline: impl Into<String>,
    ) -> Result<Self, ChvError> {
        let value = Self {
            kernel: String::new(),
            firmware: None,
            initial_disk: None,
            v1: Some(VmBootSpecV1::DirectKernel {
                boot_set,
                cmdline: cmdline.into(),
            }),
        };
        value.validate()?;
        Ok(value)
    }

    /// Construct a v1 firmware boot specification.
    pub fn firmware_v1(firmware: BootArtifactRef) -> Result<Self, ChvError> {
        let value = Self {
            kernel: String::new(),
            firmware: None,
            initial_disk: None,
            v1: Some(VmBootSpecV1::Firmware { firmware }),
        };
        value.validate()?;
        Ok(value)
    }

    pub fn mode(&self) -> BootMode {
        match &self.v1 {
            Some(v1) => v1.mode(),
            None => {
                if self.firmware.is_some() {
                    BootMode::Firmware
                } else {
                    BootMode::DirectKernel
                }
            }
        }
    }

    /// True when this is the legacy path-based shape rather than v1.
    pub fn is_legacy(&self) -> bool {
        self.v1.is_none()
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        if let Some(v1) = &self.v1 {
            if !self.kernel.trim().is_empty()
                || self.firmware.is_some()
                || self.initial_disk.is_some()
            {
                return Err(ChvError::InvalidArgument {
                    field: "boot".to_string(),
                    reason: "v1 boot shape must not carry legacy kernel, firmware, or initial_disk fields"
                        .to_string(),
                });
            }
            return v1.validate();
        }
        require_non_empty("boot.kernel", &self.kernel)?;
        if let Some(firmware) = &self.firmware {
            require_non_empty("boot.firmware", firmware)?;
        }
        Ok(())
    }
}

impl Serialize for BootSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(v1) = &self.v1 {
            return v1.serialize(serializer);
        }
        #[derive(Serialize)]
        struct LegacyBootSpec<'a> {
            kernel: &'a str,
            firmware: &'a Option<String>,
            initial_disk: &'a Option<String>,
        }
        LegacyBootSpec {
            kernel: &self.kernel,
            firmware: &self.firmware,
            initial_disk: &self.initial_disk,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBootSpec {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    firmware: Option<serde_json::Value>,
    #[serde(default)]
    boot_set: Option<serde_json::Value>,
    #[serde(default)]
    cmdline: Option<serde_json::Value>,
    #[serde(default)]
    kernel: Option<serde_json::Value>,
    #[serde(default)]
    initial_disk: Option<serde_json::Value>,
}

impl<'de> Deserialize<'de> for BootSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawBootSpec::deserialize(deserializer)?;
        let is_v1 = raw.version.is_some()
            || raw.mode.is_some()
            || raw.boot_set.is_some()
            || raw.cmdline.is_some()
            || raw.firmware.as_ref().is_some_and(|v| v.is_object());
        if is_v1 {
            // Build the v1 shape strictly; legacy keys in a v1 object are
            // rejected rather than silently ignored.
            let version = raw.version.ok_or_else(|| {
                D::Error::custom(ChvError::InvalidArgument {
                    field: "boot.version".to_string(),
                    reason: "v1 boot shape requires version".to_string(),
                })
            })?;
            let mode = raw.mode.ok_or_else(|| {
                D::Error::custom(ChvError::InvalidArgument {
                    field: "boot.mode".to_string(),
                    reason: "v1 boot shape requires mode".to_string(),
                })
            })?;
            let v1 = VmBootSpecV1::from_raw(RawVmBootSpecV1 {
                version,
                mode,
                firmware: raw.firmware,
                boot_set: raw.boot_set,
                cmdline: raw.cmdline,
                kernel: raw.kernel,
                initial_disk: raw.initial_disk,
            })
            .map_err(D::Error::custom)?;
            return Ok(Self {
                kernel: String::new(),
                firmware: None,
                initial_disk: None,
                v1: Some(v1),
            });
        }
        if raw.version.is_some() || raw.mode.is_some() {
            return Err(D::Error::custom("incomplete v1 boot shape"));
        }
        let kernel_value = raw.kernel.ok_or_else(|| {
            D::Error::custom(ChvError::InvalidArgument {
                field: "boot.kernel".to_string(),
                reason: "kernel is required for legacy boot shape".to_string(),
            })
        })?;
        let kernel = kernel_value
            .as_str()
            .ok_or_else(|| {
                D::Error::custom(ChvError::InvalidArgument {
                    field: "boot.kernel".to_string(),
                    reason: "must be a string".to_string(),
                })
            })?
            .to_string();
        let firmware = match raw.firmware {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(value)) => Some(value),
            Some(_) => {
                return Err(D::Error::custom(ChvError::InvalidArgument {
                    field: "boot.firmware".to_string(),
                    reason: "legacy firmware must be a string or null".to_string(),
                }))
            }
        };
        let initial_disk = match raw.initial_disk {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(value)) => Some(value),
            Some(_) => {
                return Err(D::Error::custom(ChvError::InvalidArgument {
                    field: "boot.initial_disk".to_string(),
                    reason: "legacy initial_disk must be a string or null".to_string(),
                }))
            }
        };
        let value = Self {
            kernel,
            firmware,
            initial_disk,
            v1: None,
        };
        value.validate().map_err(D::Error::custom)?;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(
        media_type: BootArtifactMediaType,
        digest_byte: char,
        size: u64,
    ) -> BootArtifactRef {
        BootArtifactRef {
            digest: format!("sha256:{}", digest_byte.to_string().repeat(64)),
            size_bytes: size,
            media_type,
            architecture: "x86_64".to_string(),
        }
    }

    fn manifest() -> BootArtifactSetManifest {
        BootArtifactSetManifest {
            version: 1,
            architecture: "x86_64".to_string(),
            kernel_release: "6.8.0-000-generic".to_string(),
            source_image_digest: format!("sha256:{}", "a".repeat(64)),
            kernel: artifact(BootArtifactMediaType::Kernel, 'b', 1024),
            initramfs: Some(artifact(BootArtifactMediaType::Initramfs, 'c', 2048)),
        }
    }

    #[test]
    fn v1_firmware_round_trip() {
        let spec = BootSpec::firmware_v1(artifact(BootArtifactMediaType::Firmware, 'd', 4096))
            .expect("valid");
        let json = serde_json::to_value(&spec).expect("serialize");
        assert_eq!(json["version"], 1);
        assert_eq!(json["mode"], "firmware");
        assert!(json.get("kernel").is_none());
        assert!(json.get("boot_set").is_none());
        let parsed: BootSpec = serde_json::from_value(json).expect("parse");
        assert_eq!(parsed, spec);
        assert_eq!(parsed.mode(), BootMode::Firmware);
    }

    #[test]
    fn v1_direct_kernel_round_trip() {
        let set = BootArtifactSetRef::new(format!("sha256:{}", "e".repeat(64))).expect("ref");
        let spec =
            BootSpec::direct_kernel(set, "console=hvc0 root=/dev/vda1 rw").expect("valid direct");
        let json = serde_json::to_value(&spec).expect("serialize");
        assert_eq!(json["version"], 1);
        assert_eq!(json["mode"], "direct_kernel");
        assert_eq!(json["cmdline"], "console=hvc0 root=/dev/vda1 rw");
        assert!(json.get("firmware").is_none());
        let parsed: BootSpec = serde_json::from_value(json).expect("parse");
        assert_eq!(parsed, spec);
        assert_eq!(parsed.mode(), BootMode::DirectKernel);
    }

    #[test]
    fn legacy_firmware_and_no_firmware_read() {
        let firmware: BootSpec = serde_json::from_value(serde_json::json!({
            "kernel": "/boot/kernel",
            "firmware": "/usr/share/CLOUDHV.fd",
            "initial_disk": null
        }))
        .expect("legacy firmware");
        assert_eq!(firmware.mode(), BootMode::Firmware);
        assert!(firmware.is_legacy());

        let direct: BootSpec = serde_json::from_value(serde_json::json!({
            "kernel": "/boot/vmlinux"
        }))
        .expect("legacy direct");
        assert_eq!(direct.mode(), BootMode::DirectKernel);
        assert!(direct.is_legacy());
        let serialized = serde_json::to_value(&direct).expect("serialize");
        assert_eq!(
            serialized,
            serde_json::json!({
                "kernel": "/boot/vmlinux",
                "firmware": null,
                "initial_disk": null
            })
        );
    }

    #[test]
    fn malformed_mixed_modes_rejected() {
        for value in [
            serde_json::json!({
                "version": 1,
                "mode": "direct_kernel",
                "firmware": artifact(BootArtifactMediaType::Firmware, 'a', 1),
                "boot_set": {"digest": format!("sha256:{}", "b".repeat(64))},
                "cmdline": "root=/dev/vda"
            }),
            serde_json::json!({
                "version": 1,
                "mode": "firmware",
                "firmware": artifact(BootArtifactMediaType::Firmware, 'a', 1),
                "cmdline": "root=/dev/vda"
            }),
            serde_json::json!({
                "version": 1,
                "mode": "direct_kernel",
                "kernel": "/boot/vmlinux",
                "boot_set": {"digest": format!("sha256:{}", "b".repeat(64))},
                "cmdline": "root=/dev/vda"
            }),
            serde_json::json!({
                "version": 1,
                "mode": "unknown",
                "firmware": artifact(BootArtifactMediaType::Firmware, 'a', 1)
            }),
        ] {
            assert!(serde_json::from_value::<BootSpec>(value).is_err());
        }
    }

    #[test]
    fn invalid_digest_cmdline_and_artifact_fields_rejected() {
        let bad_digest = BootArtifactSetRef {
            digest: format!("sha256:{}", "A".repeat(64)),
        };
        assert!(bad_digest.validate().is_err());
        assert!(BootArtifactSetRef::new("SHA256:bad").is_err());
        let set = BootArtifactSetRef::new(format!("sha256:{}", "e".repeat(64))).unwrap();
        assert!(BootSpec::direct_kernel(set.clone(), "   ").is_err());
        assert!(BootSpec::direct_kernel(set.clone(), "root=/dev/vda\nreboot").is_err());
        assert!(BootSpec::direct_kernel(set, "x".repeat(MAX_BOOT_CMDLINE_BYTES + 1)).is_err());

        let mut zero = artifact(BootArtifactMediaType::Kernel, 'b', 0);
        assert!(zero.validate("x", BootArtifactMediaType::Kernel).is_err());
        zero.size_bytes = 10;
        assert!(zero
            .validate("x", BootArtifactMediaType::Initramfs)
            .is_err());
        zero.media_type = BootArtifactMediaType::Kernel;
        zero.architecture = "aarch64".to_string();
        let mut m = manifest();
        m.kernel = zero;
        assert!(m.validate().is_err());
    }

    #[test]
    fn manifest_digest_is_stable_and_verifiable() {
        let m = manifest();
        let ref1 = m.reference().expect("reference");
        assert_eq!(ref1.digest, m.digest().expect("digest"));
        m.verify_reference(&ref1).expect("match");
        let mut changed = m.clone();
        changed.kernel.size_bytes += 1;
        assert!(matches!(
            changed.verify_reference(&ref1),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));
    }
}
