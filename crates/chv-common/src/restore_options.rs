//! CHV-owned Cloud Hypervisor v53 snapshot restore options.
//!
//! This module is the single source of truth for the optional advanced
//! `vm.restore` fields exposed by the BFF, `chvctl`, the control plane, the
//! Core journal, and the runtime adapter:
//!
//! - `prefault`: pre-fault guest memory during restore (default `false`);
//! - `memory_restore_mode`: `Copy` or `OnDemand` (default `Copy`).
//!
//! Both keys are always serialized explicitly on every `vm.restore` request
//! using the CHV-owned defaults when the operator omitted them, so the
//! effective requests are pinned to Cloud Hypervisor v53 semantics rather
//! than relying on implicit upstream defaults. The validation rules (including
//! the invalid `prefault=true` + `OnDemand` combination) are shared so no
//! surface can drift.

use serde::{Deserialize, Serialize};
use std::fmt;

/// CHV-owned default `prefault` restore option.
pub const DEFAULT_RESTORE_PREFAULT: bool = false;
/// CHV-owned default `memory_restore_mode` restore option.
pub const DEFAULT_MEMORY_RESTORE_MODE: MemoryRestoreMode = MemoryRestoreMode::Copy;
/// Exact Cloud Hypervisor v53 error wording for the invalid combination.
pub const PREFAULT_ONDEMAND_CONFLICT: &str =
    "'prefault' cannot be combined with 'memory_restore_mode=ondemand'";

/// Cloud Hypervisor v53 memory restore mode.
///
/// The wire spelling is the exact Cloud Hypervisor serde variant name
/// (`Copy` / `OnDemand`). Parsing operator input is case-insensitive and
/// canonicalizes to that exact spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MemoryRestoreMode {
    /// Copy the snapshot memory into guest RAM during restore.
    #[default]
    #[serde(rename = "Copy")]
    Copy,
    /// Fault snapshot memory pages from the backing file on demand.
    #[serde(rename = "OnDemand")]
    OnDemand,
}

impl MemoryRestoreMode {
    /// The exact Cloud Hypervisor v53 wire/CLI token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::OnDemand => "OnDemand",
        }
    }

    /// Parse a case-insensitive operator token into the canonical mode.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "copy" => Some(Self::Copy),
            "ondemand" | "on_demand" => Some(Self::OnDemand),
            _ => None,
        }
    }
}

impl fmt::Display for MemoryRestoreMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A structured validation failure for snapshot restore options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOptionsError {
    pub field: &'static str,
    pub reason: String,
}

impl RestoreOptionsError {
    fn new(field: &'static str, reason: impl Into<String>) -> Self {
        Self {
            field,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for RestoreOptionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

impl std::error::Error for RestoreOptionsError {}

/// Optional operator-supplied restore overrides carried from admission to
/// the runtime adapter.
///
/// `None` fields mean "omitted; apply the CHV default". The struct is omitted
/// from serialized Core journal commands when empty so pre-existing request
/// fingerprints remain byte-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreOptions {
    /// Pre-fault guest memory during restore. `None` defaults to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefault: Option<bool>,
    /// Memory restore mode. `None` defaults to `Copy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_restore_mode: Option<MemoryRestoreMode>,
}

impl RestoreOptions {
    /// True when no override was supplied.
    pub const fn is_none(&self) -> bool {
        self.prefault.is_none() && self.memory_restore_mode.is_none()
    }

    /// True when at least one override was supplied.
    pub const fn is_some(&self) -> bool {
        !self.is_none()
    }

    /// Validate and resolve these overrides into effective CH v53 values.
    pub fn resolve(self) -> Result<ResolvedRestoreOptions, RestoreOptionsError> {
        if self.prefault == Some(true)
            && self.memory_restore_mode == Some(MemoryRestoreMode::OnDemand)
        {
            return Err(RestoreOptionsError::new(
                "memory_restore_mode",
                PREFAULT_ONDEMAND_CONFLICT,
            ));
        }
        Ok(ResolvedRestoreOptions {
            prefault: self.prefault.unwrap_or(DEFAULT_RESTORE_PREFAULT),
            memory_restore_mode: self
                .memory_restore_mode
                .unwrap_or(DEFAULT_MEMORY_RESTORE_MODE),
        })
    }

    /// Validate an optional override set.
    pub fn validate(self) -> Result<(), RestoreOptionsError> {
        self.resolve().map(|_| ())
    }

    /// Canonical encoding for durable replay discriminator suffixes.
    pub fn canonical_token(self) -> String {
        let prefault = match self.prefault {
            Some(true) => "true",
            Some(false) => "false",
            None => "unset",
        };
        let mode = match self.memory_restore_mode {
            Some(mode) => mode.as_str(),
            None => "unset",
        };
        format!("prefault={prefault};memory_restore_mode={mode}")
    }

    /// Decode the canonical token produced by [`Self::canonical_token`].
    pub fn parse_canonical_token(raw: &str) -> Option<Self> {
        let mut fields = raw.split(';');
        let pref = fields.next()?.strip_prefix("prefault=")?;
        let prefault = match pref {
            "unset" => None,
            "true" => Some(true),
            "false" => Some(false),
            _ => return None,
        };
        let mode_field = fields.next()?.strip_prefix("memory_restore_mode=")?;
        let mode = match mode_field {
            "unset" => None,
            "Copy" => Some(MemoryRestoreMode::Copy),
            "OnDemand" => Some(MemoryRestoreMode::OnDemand),
            _ => return None,
        };
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            prefault,
            memory_restore_mode: mode,
        })
    }
}

/// Effective Cloud Hypervisor v53 restore options after defaults are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRestoreOptions {
    pub prefault: bool,
    pub memory_restore_mode: MemoryRestoreMode,
}

impl Default for ResolvedRestoreOptions {
    fn default() -> Self {
        Self {
            prefault: DEFAULT_RESTORE_PREFAULT,
            memory_restore_mode: DEFAULT_MEMORY_RESTORE_MODE,
        }
    }
}

impl ResolvedRestoreOptions {
    /// Resolve optional overrides.
    pub fn from_options(options: RestoreOptions) -> Result<Self, RestoreOptionsError> {
        options.resolve()
    }

    /// True when the guest may fault memory pages from the snapshot backing
    /// file for as long as it runs.
    pub const fn requires_snapshot_backing(self) -> bool {
        matches!(self.memory_restore_mode, MemoryRestoreMode::OnDemand)
    }
}

#[derive(Serialize)]
struct RestoreRequestBody<'a> {
    source_url: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume: Option<bool>,
    prefault: bool,
    memory_restore_mode: MemoryRestoreMode,
}

/// Serialize the exact Cloud Hypervisor v53 `vm.restore` JSON body with
/// explicit `prefault` and `memory_restore_mode` keys.
///
/// The fresh restore path passes `resume = Some(false)` (leaving the VM paused
/// for supervised resume); the legacy in-place path keeps omitting `resume`.
pub fn serialize_restore_body(
    source_url: &str,
    resume: Option<bool>,
    options: ResolvedRestoreOptions,
) -> Result<String, serde_json::Error> {
    serde_json::to_string(&RestoreRequestBody {
        source_url,
        resume,
        prefault: options.prefault,
        memory_restore_mode: options.memory_restore_mode,
    })
}

/// Failure decoding a durable restore correlation payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreCorrelationError(pub String);

impl fmt::Display for RestoreCorrelationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RestoreCorrelationError {}

const RESTORE_OPTIONS_CORRELATION_PREFIX: &str = "restore_options_v1=";
const RESTORE_CORRELATION_SOURCE_MARKER: &str = ";source=";

/// Decode the durable operation correlation payload for `RestoreSnapshot`.
///
/// Legacy rows store the raw source path (or historically `source=<path>`).
/// Requests carrying explicit restore options use an unambiguous prefix form:
/// `restore_options_v1=prefault=...;memory_restore_mode=...;source=<path>`.
///
/// Encoded rows that are malformed fail closed with an error instead of
/// silently falling back to a raw source path.
pub fn decode_restore_correlation(
    correlation_id: Option<&str>,
) -> Result<Option<(&str, RestoreOptions)>, RestoreCorrelationError> {
    let Some(raw) = correlation_id else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(rest) = trimmed.strip_prefix(RESTORE_OPTIONS_CORRELATION_PREFIX) {
        let (token, source) = rest
            .split_once(RESTORE_CORRELATION_SOURCE_MARKER)
            .ok_or_else(|| {
                RestoreCorrelationError(
                    "malformed encoded RestoreSnapshot correlation payload".to_string(),
                )
            })?;
        let options = RestoreOptions::parse_canonical_token(token).ok_or_else(|| {
            RestoreCorrelationError(
                "malformed restore options in RestoreSnapshot correlation payload".to_string(),
            )
        })?;
        options.validate().map_err(|error| {
            RestoreCorrelationError(format!(
                "invalid restore options in RestoreSnapshot correlation payload: {error}"
            ))
        })?;
        if source.is_empty() {
            return Err(RestoreCorrelationError(
                "RestoreSnapshot correlation payload has an empty source".to_string(),
            ));
        }
        return Ok(Some((source, options)));
    }
    if let Some(rest) = trimmed.strip_prefix("source=") {
        // Historical prefixed form: options are absent, source is the rest.
        if rest.is_empty() {
            return Ok(None);
        }
        return Ok(Some((rest, RestoreOptions::default())));
    }
    Ok(Some((trimmed, RestoreOptions::default())))
}

/// Decode only the source from a durable restore correlation payload.
pub fn decode_restore_correlation_source(correlation_id: Option<&str>) -> Option<&str> {
    match decode_restore_correlation(correlation_id) {
        Ok(Some((source, _))) => Some(source),
        _ => None,
    }
}

/// Encode the durable correlation payload for `RestoreSnapshot`.
///
/// When no options were supplied, the legacy raw source and the legacy
/// `source=<path>` lookup form remain byte-identical. Explicit options use a
/// prefix form whose suffix preserves the exact source path.
pub fn encode_restore_correlation(source: &str, options: RestoreOptions) -> String {
    if options.is_none() {
        return source.to_string();
    }
    format!(
        "{RESTORE_OPTIONS_CORRELATION_PREFIX}{}{RESTORE_CORRELATION_SOURCE_MARKER}{source}",
        options.canonical_token()
    )
}

/// Legacy-compatible idempotency discriminator for `RestoreSnapshot`.
pub fn restore_correlation_discriminator(source: &str, options: RestoreOptions) -> String {
    if options.is_none() {
        format!("source={source}")
    } else {
        format!(
            "restore_options_v1={};source={source}",
            options.canonical_token()
        )
    }
}

/// SQL suffix predicate helper data for matching both legacy and encoded
/// restore correlation rows by source. Returns the exact encoded suffix that
/// ends an encoded correlation payload.
pub fn encoded_restore_correlation_source_suffix(source: &str) -> String {
    format!("{RESTORE_CORRELATION_SOURCE_MARKER}{source}")
}

/// Prefix used to distinguish encoded restore correlation rows.
pub const ENCODED_RESTORE_CORRELATION_PREFIX: &str = RESTORE_OPTIONS_CORRELATION_PREFIX;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_defaults_are_explicit_and_stable() {
        let resolved = RestoreOptions::default().resolve().unwrap();
        assert!(!resolved.prefault);
        assert_eq!(resolved.memory_restore_mode, MemoryRestoreMode::Copy);
        assert_eq!(
            serialize_restore_body("file:///snap", None, resolved).unwrap(),
            r#"{"source_url":"file:///snap","prefault":false,"memory_restore_mode":"Copy"}"#
        );
        assert_eq!(
            serialize_restore_body("file:///snap", Some(false), resolved).unwrap(),
            r#"{"source_url":"file:///snap","resume":false,"prefault":false,"memory_restore_mode":"Copy"}"#
        );
    }

    #[test]
    fn restore_overrides_serialize_canonical_tokens() {
        let resolved = RestoreOptions {
            prefault: Some(true),
            memory_restore_mode: Some(MemoryRestoreMode::Copy),
        }
        .resolve()
        .unwrap();
        assert_eq!(
            serialize_restore_body("file:///snap", Some(false), resolved).unwrap(),
            r#"{"source_url":"file:///snap","resume":false,"prefault":true,"memory_restore_mode":"Copy"}"#
        );
        let resolved = RestoreOptions {
            prefault: Some(false),
            memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
        }
        .resolve()
        .unwrap();
        assert_eq!(
            serialize_restore_body("file:///snap", None, resolved).unwrap(),
            r#"{"source_url":"file:///snap","prefault":false,"memory_restore_mode":"OnDemand"}"#
        );
    }

    #[test]
    fn restore_rejects_prefault_with_ondemand() {
        let error = RestoreOptions {
            prefault: Some(true),
            memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
        }
        .validate()
        .unwrap_err();
        assert_eq!(error.field, "memory_restore_mode");
        assert_eq!(error.reason, PREFAULT_ONDEMAND_CONFLICT);
    }

    #[test]
    fn memory_restore_mode_parses_case_insensitively_and_wire_exactly() {
        assert_eq!(
            MemoryRestoreMode::parse("ondemand"),
            Some(MemoryRestoreMode::OnDemand)
        );
        assert_eq!(
            MemoryRestoreMode::parse("COPY"),
            Some(MemoryRestoreMode::Copy)
        );
        assert_eq!(MemoryRestoreMode::parse("other"), None);
        assert_eq!(
            serde_json::to_string(&MemoryRestoreMode::OnDemand).unwrap(),
            "\"OnDemand\""
        );
        assert!(serde_json::from_str::<MemoryRestoreMode>("\"ondemand\"").is_err());
    }

    #[test]
    fn restore_options_omitted_serializes_as_empty_object_fields() {
        let value = serde_json::to_value(RestoreOptions::default()).unwrap();
        assert_eq!(value, serde_json::json!({}));
        let decoded: RestoreOptions = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(decoded.is_none());
        let decoded: RestoreOptions = serde_json::from_value(serde_json::json!({
            "prefault": true,
            "memory_restore_mode": "OnDemand"
        }))
        .unwrap();
        assert_eq!(decoded.prefault, Some(true));
        assert_eq!(
            decoded.memory_restore_mode,
            Some(MemoryRestoreMode::OnDemand)
        );
    }

    #[test]
    fn restore_correlation_legacy_and_encoded_roundtrip() {
        assert_eq!(
            encode_restore_correlation("snap-1", RestoreOptions::default()),
            "snap-1"
        );
        assert_eq!(
            decode_restore_correlation(Some("snap-1")).unwrap(),
            Some(("snap-1", RestoreOptions::default()))
        );
        assert_eq!(
            decode_restore_correlation(Some("source=snap-1")).unwrap(),
            Some(("snap-1", RestoreOptions::default()))
        );

        let options = RestoreOptions {
            prefault: Some(false),
            memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
        };
        let encoded = encode_restore_correlation("/vms/vm/snapshots/snap-1", options);
        assert_eq!(
            decode_restore_correlation(Some(&encoded)).unwrap(),
            Some(("/vms/vm/snapshots/snap-1", options))
        );
        assert!(
            decode_restore_correlation(Some("restore_options_v1=garbage")).is_err(),
            "malformed encoded payloads must fail closed"
        );
    }
}
