//! Stable, CHV-owned SMBIOS platform identity (#1250).
//!
//! Every CHV VM carries a server-generated UUID and its durable VM id as the
//! platform serial number. All boundaries (control-plane storage/dispatch,
//! Core definitions, agent specs, runtime payload, restore comparison, and
//! read models) share these rules so a guest-visible identity cannot drift.

use serde::{Deserialize, Serialize};

/// Maximum number of optional SMBIOS OEM strings.
pub const MAX_PLATFORM_OEM_STRINGS: usize = 8;
/// Maximum byte length of one OEM string or the platform serial number.
pub const MAX_PLATFORM_STRING_LEN: usize = 64;

/// Optional platform identity carried with a VM definition/spec.
///
/// `uuid` is the canonical lowercase hyphenated RFC-4122 UUID. `oem_strings`
/// defaults to empty and is omitted from serialization when empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformIdentity {
    pub uuid: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oem_strings: Vec<String>,
}

impl PlatformIdentity {
    /// Construct an identity with no OEM strings.
    pub fn new(uuid: impl Into<String>) -> Self {
        Self {
            uuid: uuid.into(),
            oem_strings: Vec::new(),
        }
    }

    /// Validate the UUID and optional OEM strings (the serial is validated
    /// separately against the VM id).
    pub fn validate(&self) -> Result<(), String> {
        validate_platform_uuid(&self.uuid)?;
        validate_platform_oem_strings(&self.oem_strings)
    }

    /// Validate the full identity, including the VM-id serial number.
    pub fn validate_with_vm_id(&self, vm_id: &str) -> Result<(), String> {
        validate_platform_uuid(&self.uuid)?;
        validate_platform_serial_number(vm_id)?;
        validate_platform_oem_strings(&self.oem_strings)
    }
}

/// Validate an update transition for the one-time platform identity.
///
/// `None -> Some` is the single permitted assignment (existing VMs gain the
/// identity once at their next dispatch). A persisted identity is immutable:
/// changing or removing it is refused.
pub fn validate_platform_identity_transition(
    current: Option<&PlatformIdentity>,
    next: Option<&PlatformIdentity>,
) -> Result<(), String> {
    match (current, next) {
        (None, _) => Ok(()),
        (Some(_), None) => Err("platform identity cannot be removed once assigned".to_string()),
        (Some(left), Some(right)) if left == right => Ok(()),
        (Some(_), Some(_)) => Err("platform identity cannot change once assigned".to_string()),
    }
}

/// Generate an RFC-4122 version-4 UUID in canonical lowercase
/// `8-4-4-4-12` form without adding a `uuid` dependency.
pub fn generate_platform_uuid() -> String {
    use rand::RngExt;
    let mut bytes: [u8; 16] = rand::rng().random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// Canonical lowercase hyphenated UUID: 36 bytes, groups `8-4-4-4-12`, all
/// hex digits lowercase.
pub fn validate_platform_uuid(uuid: &str) -> Result<(), String> {
    let bytes = uuid.as_bytes();
    if bytes.len() != 36 {
        return Err("system_uuid must be a 36-byte canonical UUID".to_string());
    }
    for (index, byte) in bytes.iter().enumerate() {
        let is_hyphen = matches!(index, 8 | 13 | 18 | 23);
        if is_hyphen {
            if *byte != b'-' {
                return Err("system_uuid must use hyphenated 8-4-4-4-12 form".to_string());
            }
        } else if !matches!(*byte, b'0'..=b'9' | b'a'..=b'f') {
            return Err(
                "system_uuid must contain lowercase hexadecimal digits in 8-4-4-4-12 form"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// VM-id serial number: 1..=64 printable ASCII bytes, no controls/NUL.
pub fn validate_platform_serial_number(serial: &str) -> Result<(), String> {
    let bytes = serial.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PLATFORM_STRING_LEN {
        return Err(format!(
            "system_serial_number must be 1..={MAX_PLATFORM_STRING_LEN} bytes"
        ));
    }
    if !bytes.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
        return Err(
            "system_serial_number must contain only printable ASCII with no controls/NUL"
                .to_string(),
        );
    }
    Ok(())
}

/// Optional OEM strings: at most 8 non-empty entries, each 1..=64 printable
/// ASCII bytes with no controls/NUL.
pub fn validate_platform_oem_strings(oem_strings: &[String]) -> Result<(), String> {
    if oem_strings.len() > MAX_PLATFORM_OEM_STRINGS {
        return Err(format!(
            "oem_strings must contain at most {MAX_PLATFORM_OEM_STRINGS} entries"
        ));
    }
    for entry in oem_strings {
        let bytes = entry.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_PLATFORM_STRING_LEN {
            return Err(format!(
                "each oem_strings entry must be 1..={MAX_PLATFORM_STRING_LEN} bytes"
            ));
        }
        if !bytes.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
            return Err(
                "each oem_strings entry must contain only printable ASCII with no controls/NUL"
                    .to_string(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_uuid_is_canonical_v4() {
        let uuid = generate_platform_uuid();
        validate_platform_uuid(&uuid).unwrap();
        assert_eq!(uuid.as_bytes()[14], b'4');
        assert!(matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_ne!(uuid, generate_platform_uuid());
    }

    #[test]
    fn rejects_invalid_uuids() {
        for bad in [
            "",
            "550e8400e29b41d4a716446655440000",
            "550E8400-E29B-41D4-A716-446655440000",
            "550e8400-e29b-41d4-a716-44665544000g",
            "550e8400-e29b_41d4-a716-446655440000",
            "550e8400-e29b-41d4-a716-446655440000 ",
        ] {
            assert!(validate_platform_uuid(bad).is_err(), "accepted {bad:?}");
        }
        validate_platform_uuid("550e8400-e29b-41d4-a716-446655440000").unwrap();
    }

    #[test]
    fn validates_serial_bounds_and_printability() {
        validate_platform_serial_number("a").unwrap();
        validate_platform_serial_number(&"a".repeat(64)).unwrap();
        for bad in [
            "".to_string(),
            "a".repeat(65),
            "bad\nserial".to_string(),
            "bad\u{0}serial".to_string(),
            "bad\u{7f}serial".to_string(),
        ] {
            assert!(
                validate_platform_serial_number(&bad).is_err(),
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn validates_oem_strings_bounds_and_printability() {
        validate_platform_oem_strings(&[]).unwrap();
        validate_platform_oem_strings(&vec!["x".to_string(); 8]).unwrap();
        assert!(validate_platform_oem_strings(&vec!["x".to_string(); 9]).is_err());
        for bad in [
            vec![String::new()],
            vec!["x".repeat(65)],
            vec!["line\nbreak".to_string()],
            vec!["nul\u{0}".to_string()],
        ] {
            assert!(
                validate_platform_oem_strings(&bad).is_err(),
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn identity_round_trips_and_defaults_oem_strings() {
        let identity: PlatformIdentity =
            serde_json::from_str(r#"{"uuid":"550e8400-e29b-41d4-a716-446655440000"}"#).unwrap();
        assert!(identity.oem_strings.is_empty());
        let json = serde_json::to_value(&identity).unwrap();
        assert!(json.get("oem_strings").is_none());
        identity
            .validate_with_vm_id("0123456789abcdef0123456789abcdef")
            .unwrap();
    }

    #[test]
    fn platform_transition_allows_one_time_assignment_only() {
        let some = PlatformIdentity::new("550e8400-e29b-41d4-a716-446655440000");
        let other = PlatformIdentity::new("6ba7b810-9dad-41d1-80b4-00c04fd430c8");
        validate_platform_identity_transition(None, None).unwrap();
        validate_platform_identity_transition(None, Some(&some)).unwrap();
        validate_platform_identity_transition(Some(&some), Some(&some)).unwrap();
        assert!(validate_platform_identity_transition(Some(&some), None).is_err());
        assert!(validate_platform_identity_transition(Some(&some), Some(&other)).is_err());
    }
}
