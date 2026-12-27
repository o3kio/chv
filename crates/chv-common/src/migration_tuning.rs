//! CHV-owned Cloud Hypervisor v53 migration send tuning.
//!
//! This module is the single source of truth for the four explicit tuning
//! fields CHV sends on every `vm.send-migration` request:
//! `downtime_ms`, `timeout_s`, `timeout_strategy`, and `connections`.
//! The defaults are CHV policy pinned to the Cloud Hypervisor v53 semantics,
//! not implicit upstream defaults: every request serializes all four keys.
//!
//! The validation rules are shared by the runtime adapter, the control-plane
//! admission path, the BFF, and the CLI so none of those surfaces can drift.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

/// CHV-owned default maximum migration downtime in milliseconds.
pub const DEFAULT_MIGRATION_DOWNTIME_MS: u64 = 300;
/// CHV-owned default migration timeout in seconds.
pub const DEFAULT_MIGRATION_TIMEOUT_S: u64 = 3600;
/// CHV-owned default number of parallel migration TCP connections.
pub const DEFAULT_MIGRATION_CONNECTIONS: u32 = 1;
/// Smallest accepted `downtime_ms`.
pub const MIN_MIGRATION_DOWNTIME_MS: u64 = 1;
/// Smallest accepted `timeout_s`.
pub const MIN_MIGRATION_TIMEOUT_S: u64 = 1;
/// Smallest accepted `connections`.
pub const MIN_MIGRATION_CONNECTIONS: u32 = 1;
/// Largest accepted `connections` (Cloud Hypervisor v53 `MAX_MIGRATION_CONNECTIONS`).
pub const MAX_MIGRATION_CONNECTIONS: u32 = 128;
/// Fixed bounded adapter HTTP timeout for the `vm.send-migration` API call.
///
/// Cloud Hypervisor's v53 `vm.send-migration` returns after spawning the
/// asynchronous migration worker; this bound only prevents a wedged HTTP
/// read from holding the agent forever. It is deliberately distinct from the
/// worker-side `timeout_s` and matches the existing receive-migration bound.
pub const MIGRATION_HTTP_SEND_TIMEOUT_SECS: u64 = 2 * 60 * 60;
/// Bounded grace added to the worker-side `timeout_s` when waiting for the
/// asynchronous migration worker to reach a terminal state.
pub const MIGRATION_COMPLETION_GRACE_SECS: u64 = 60;
/// Upper cap applied to `timeout_s` when deriving the completion wait bound
/// (7 days), so an extreme operator value cannot make the agent wait
/// unbounded or overflow an `Instant`.
pub const MAX_MIGRATION_COMPLETION_TIMEOUT_SECS: u64 = 7 * 24 * 60 * 60;

/// Cloud Hypervisor v53 migration timeout strategy.
///
/// The wire spelling is the Cloud Hypervisor serde variant name (`Cancel` /
/// `Ignore`). Parsing from operator input is case-insensitive and canonicalizes
/// to the exact wire spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MigrationTimeoutStrategy {
    /// Cancel the migration and keep the VM authoritative on the source.
    #[default]
    Cancel,
    /// Ignore the timeout and continue migrating.
    Ignore,
}

impl MigrationTimeoutStrategy {
    /// The exact Cloud Hypervisor JSON/CLI token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cancel => "Cancel",
            Self::Ignore => "Ignore",
        }
    }

    /// Parse a case-insensitive operator token into the canonical strategy.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "cancel" => Some(Self::Cancel),
            "ignore" => Some(Self::Ignore),
            _ => None,
        }
    }
}

impl fmt::Display for MigrationTimeoutStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A structured validation failure for migration send tuning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationTuningError {
    pub field: &'static str,
    pub reason: String,
}

impl fmt::Display for MigrationTuningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

impl std::error::Error for MigrationTuningError {}

impl MigrationTuningError {
    fn new(field: &'static str, reason: impl Into<String>) -> Self {
        Self {
            field,
            reason: reason.into(),
        }
    }
}

/// Typed CHV migration send options carried from admission to the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationSendOptions {
    /// Maximum downtime the migration aims for, in milliseconds.
    pub downtime_ms: u64,
    /// Maximum migration duration, in seconds.
    pub timeout_s: u64,
    /// Behavior when `timeout_s` expires.
    pub timeout_strategy: MigrationTimeoutStrategy,
    /// Number of parallel TCP connections.
    pub connections: u32,
}

impl MigrationSendOptions {
    /// The CHV-owned defaults for every migration send request.
    pub const fn chv_defaults() -> Self {
        Self {
            downtime_ms: DEFAULT_MIGRATION_DOWNTIME_MS,
            timeout_s: DEFAULT_MIGRATION_TIMEOUT_S,
            timeout_strategy: MigrationTimeoutStrategy::Cancel,
            connections: DEFAULT_MIGRATION_CONNECTIONS,
        }
    }

    /// Resolve optional caller-supplied tuning fields against the CHV defaults.
    ///
    /// `None` means "omitted by a legacy caller" and selects the CHV default;
    /// `Some(0)` or another out-of-range explicit value fails closed rather
    /// than being silently replaced by a default.
    pub fn resolve_optional(
        downtime_ms: Option<u64>,
        timeout_s: Option<u64>,
        timeout_strategy: Option<MigrationTimeoutStrategy>,
        connections: Option<u32>,
    ) -> Result<Self, MigrationTuningError> {
        let options = Self {
            downtime_ms: downtime_ms.unwrap_or(DEFAULT_MIGRATION_DOWNTIME_MS),
            timeout_s: timeout_s.unwrap_or(DEFAULT_MIGRATION_TIMEOUT_S),
            timeout_strategy: timeout_strategy.unwrap_or_default(),
            connections: connections.unwrap_or(DEFAULT_MIGRATION_CONNECTIONS),
        };
        options.validate()?;
        Ok(options)
    }

    /// Validate the tuning ranges and strategy.
    pub fn validate(&self) -> Result<(), MigrationTuningError> {
        if self.downtime_ms < MIN_MIGRATION_DOWNTIME_MS {
            return Err(MigrationTuningError::new(
                "downtime_ms",
                format!(
                    "must be >= {MIN_MIGRATION_DOWNTIME_MS}, got {}",
                    self.downtime_ms
                ),
            ));
        }
        if self.timeout_s < MIN_MIGRATION_TIMEOUT_S {
            return Err(MigrationTuningError::new(
                "timeout_s",
                format!(
                    "must be >= {MIN_MIGRATION_TIMEOUT_S}, got {}",
                    self.timeout_s
                ),
            ));
        }
        if self.connections < MIN_MIGRATION_CONNECTIONS
            || self.connections > MAX_MIGRATION_CONNECTIONS
        {
            return Err(MigrationTuningError::new(
                "connections",
                format!(
                    "must be in {MIN_MIGRATION_CONNECTIONS}..={MAX_MIGRATION_CONNECTIONS}, got {}",
                    self.connections
                ),
            ));
        }
        Ok(())
    }

    /// Validate the tuning and the destination-specific restriction.
    ///
    /// Cloud Hypervisor v53 refuses `connections > 1` for `unix:` migration
    /// endpoints, so the runtime fails closed before any socket connect or
    /// HTTP request.
    pub fn validate_for_destination_url(
        &self,
        destination_url: &str,
    ) -> Result<(), MigrationTuningError> {
        self.validate()?;
        if destination_url.starts_with("unix:") && self.connections > 1 {
            return Err(MigrationTuningError::new(
                "connections",
                format!(
                    "must be 1 for unix: migration endpoints, got {}",
                    self.connections
                ),
            ));
        }
        Ok(())
    }

    /// Fixed bounded adapter HTTP timeout for the `vm.send-migration` call.
    ///
    /// This is distinct from the Cloud Hypervisor worker-side `timeout_s`:
    /// `vm.send-migration` returns after spawning the asynchronous worker, so
    /// a timed-out HTTP call is ambiguous and never proof that the source is
    /// still running.
    pub fn http_send_timeout(&self) -> Duration {
        Duration::from_secs(MIGRATION_HTTP_SEND_TIMEOUT_SECS)
    }

    /// Completion wait deadline derived from the worker-side `timeout_s`.
    ///
    /// The worker enforces `timeout_s` and, under `Cancel`, resumes the source
    /// after cancelling. The adapter waits `timeout_s` (capped to a bounded
    /// representable maximum) plus a bounded grace so it observes the worker's
    /// terminal state instead of cutting it early. The control plane's
    /// `MigrationConfig.total_timeout_seconds`/phase timeouts remain the
    /// outer migration deadline.
    pub fn completion_wait_timeout(&self) -> Duration {
        let capped = self.timeout_s.min(MAX_MIGRATION_COMPLETION_TIMEOUT_SECS);
        Duration::from_secs(capped.saturating_add(MIGRATION_COMPLETION_GRACE_SECS))
    }

    /// Deadline for the completion wait, or `None` when the derived duration
    /// cannot be represented relative to `now` (fail closed rather than wait
    /// unbounded).
    pub fn completion_deadline(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        now.checked_add(self.completion_wait_timeout())
    }

    /// Serialize the exact Cloud Hypervisor `vm.send-migration` JSON body.
    ///
    /// All five keys (`destination_url` plus the four tuning keys) are always
    /// present, including defaults, in a stable field order.
    pub fn send_migration_body(&self, destination_url: &str) -> String {
        self.send_migration_body_with_tls_dir(destination_url, None)
    }

    /// Serialize the exact Cloud Hypervisor `vm.send-migration` JSON body
    /// with an optional ADR-056 `tls_dir`.
    ///
    /// Without `tls_dir` the historical five-key body is byte-preserved.
    /// With `tls_dir` the key is emitted immediately after `destination_url`
    /// and before the four tuning keys, in stable order.
    pub fn send_migration_body_with_tls_dir(
        &self,
        destination_url: &str,
        tls_dir: Option<&str>,
    ) -> String {
        #[derive(Serialize)]
        struct BodyWithTls<'a> {
            destination_url: &'a str,
            tls_dir: &'a str,
            downtime_ms: u64,
            timeout_s: u64,
            timeout_strategy: MigrationTimeoutStrategy,
            connections: u32,
        }
        #[derive(Serialize)]
        struct Body<'a> {
            destination_url: &'a str,
            downtime_ms: u64,
            timeout_s: u64,
            timeout_strategy: MigrationTimeoutStrategy,
            connections: u32,
        }

        #[allow(
            clippy::expect_used,
            reason = "the body contains only a string, integers, and a unit enum variant, so JSON serialization cannot fail"
        )]
        let body = match tls_dir {
            Some(tls_dir) => serde_json::to_string(&BodyWithTls {
                destination_url,
                tls_dir,
                downtime_ms: self.downtime_ms,
                timeout_s: self.timeout_s,
                timeout_strategy: self.timeout_strategy,
                connections: self.connections,
            }),
            None => serde_json::to_string(&Body {
                destination_url,
                downtime_ms: self.downtime_ms,
                timeout_s: self.timeout_s,
                timeout_strategy: self.timeout_strategy,
                connections: self.connections,
            }),
        }
        .expect("serializing migration send body cannot fail");
        body
    }
}

/// Serialize the exact Cloud Hypervisor `vm.receive-migration` JSON body.
///
/// Without `tls_dir` the historical single-key body is byte-preserved. With
/// `tls_dir` the key is emitted after `receiver_url`.
pub fn receive_migration_body(receiver_url: &str, tls_dir: Option<&str>) -> String {
    #[derive(Serialize)]
    struct BodyWithTls<'a> {
        receiver_url: &'a str,
        tls_dir: &'a str,
    }
    #[derive(Serialize)]
    struct Body<'a> {
        receiver_url: &'a str,
    }
    #[allow(
        clippy::expect_used,
        reason = "the body contains only strings, so JSON serialization cannot fail"
    )]
    match tls_dir {
        Some(tls_dir) => serde_json::to_string(&BodyWithTls {
            receiver_url,
            tls_dir,
        }),
        None => serde_json::to_string(&Body { receiver_url }),
    }
    .expect("serializing migration receive body cannot fail")
}

impl Default for MigrationSendOptions {
    fn default() -> Self {
        Self::chv_defaults()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_chv_owned_v53_values() {
        let options = MigrationSendOptions::chv_defaults();
        assert_eq!(options.downtime_ms, 300);
        assert_eq!(options.timeout_s, 3600);
        assert_eq!(options.timeout_strategy, MigrationTimeoutStrategy::Cancel);
        assert_eq!(options.connections, 1);
        assert_eq!(options, MigrationSendOptions::default());
    }

    #[test]
    fn strategy_parses_case_insensitively_and_serializes_canonically() {
        assert_eq!(
            MigrationTimeoutStrategy::parse("cancel"),
            Some(MigrationTimeoutStrategy::Cancel)
        );
        assert_eq!(
            MigrationTimeoutStrategy::parse("IGNORE"),
            Some(MigrationTimeoutStrategy::Ignore)
        );
        assert_eq!(MigrationTimeoutStrategy::parse("later"), None);
        assert_eq!(
            serde_json::to_string(&MigrationTimeoutStrategy::Cancel).unwrap(),
            "\"Cancel\""
        );
        assert_eq!(
            serde_json::to_string(&MigrationTimeoutStrategy::Ignore).unwrap(),
            "\"Ignore\""
        );
    }

    #[test]
    fn validation_enforces_ranges_and_unix_connection_limit() {
        let defaults = MigrationSendOptions::default();
        assert!(defaults.validate().is_ok());

        let mut bad = defaults;
        bad.downtime_ms = 0;
        assert_eq!(bad.validate().unwrap_err().field, "downtime_ms");

        assert!(MigrationSendOptions::resolve_optional(None, None, None, None).is_ok());
        assert_eq!(
            MigrationSendOptions::resolve_optional(Some(0), None, None, None)
                .unwrap_err()
                .field,
            "downtime_ms"
        );
        assert_eq!(
            MigrationSendOptions::resolve_optional(None, None, None, Some(0))
                .unwrap_err()
                .field,
            "connections"
        );

        let mut bad = defaults;
        bad.timeout_s = 0;
        assert_eq!(bad.validate().unwrap_err().field, "timeout_s");

        let mut bad = defaults;
        bad.connections = 0;
        assert_eq!(bad.validate().unwrap_err().field, "connections");

        let mut bad = defaults;
        bad.connections = 129;
        assert_eq!(bad.validate().unwrap_err().field, "connections");

        let mut multi = defaults;
        multi.connections = 2;
        assert!(multi
            .validate_for_destination_url("tcp://10.0.0.2:49152")
            .is_ok());
        assert_eq!(
            multi
                .validate_for_destination_url("unix:/run/chv/mig.sock")
                .unwrap_err()
                .field,
            "connections"
        );
    }

    #[test]
    fn body_always_carries_all_five_keys_with_exact_values() {
        let default_body =
            MigrationSendOptions::default().send_migration_body("tcp:10.0.0.2:49152");
        assert_eq!(
            default_body,
            r#"{"destination_url":"tcp:10.0.0.2:49152","downtime_ms":300,"timeout_s":3600,"timeout_strategy":"Cancel","connections":1}"#
        );

        let override_body = MigrationSendOptions {
            downtime_ms: 750,
            timeout_s: 120,
            timeout_strategy: MigrationTimeoutStrategy::Ignore,
            connections: 4,
        }
        .send_migration_body("tcp:10.0.0.2:49152");
        assert_eq!(
            override_body,
            r#"{"destination_url":"tcp:10.0.0.2:49152","downtime_ms":750,"timeout_s":120,"timeout_strategy":"Ignore","connections":4}"#
        );
    }

    #[test]
    fn body_with_tls_dir_keeps_stable_order_and_receive_body_is_exact() {
        let options = MigrationSendOptions::default();
        assert_eq!(
            options.send_migration_body_with_tls_dir(
                "tcp:10.0.0.2:49152",
                Some("/var/lib/chv/agent/migration-tls/vm/mig/source")
            ),
            r#"{"destination_url":"tcp:10.0.0.2:49152","tls_dir":"/var/lib/chv/agent/migration-tls/vm/mig/source","downtime_ms":300,"timeout_s":3600,"timeout_strategy":"Cancel","connections":1}"#
        );
        assert_eq!(
            receive_migration_body("tcp:10.0.0.2:49152", None),
            r#"{"receiver_url":"tcp:10.0.0.2:49152"}"#
        );
        assert_eq!(
            receive_migration_body(
                "tcp:10.0.0.2:49152",
                Some("/var/lib/chv/agent/migration-tls/vm/mig/destination")
            ),
            r#"{"receiver_url":"tcp:10.0.0.2:49152","tls_dir":"/var/lib/chv/agent/migration-tls/vm/mig/destination"}"#
        );
    }

    #[test]
    fn http_send_timeout_is_bounded_and_distinct_from_worker_timeout() {
        let defaults = MigrationSendOptions::default();
        assert_eq!(
            defaults.http_send_timeout(),
            Duration::from_secs(MIGRATION_HTTP_SEND_TIMEOUT_SECS)
        );
        assert_ne!(
            defaults.http_send_timeout(),
            Duration::from_secs(defaults.timeout_s)
        );

        let short_worker_timeout = MigrationSendOptions {
            timeout_s: 120,
            ..MigrationSendOptions::default()
        };
        assert_eq!(
            short_worker_timeout.http_send_timeout(),
            defaults.http_send_timeout(),
            "the HTTP send bound must not shrink to the worker timeout"
        );
    }

    #[test]
    fn completion_wait_timeout_adds_bounded_grace_and_caps_extremes() {
        let defaults = MigrationSendOptions::default();
        assert_eq!(
            defaults.completion_wait_timeout(),
            Duration::from_secs(3600 + MIGRATION_COMPLETION_GRACE_SECS)
        );

        let huge = MigrationSendOptions {
            timeout_s: u64::MAX,
            ..MigrationSendOptions::default()
        };
        assert_eq!(
            huge.completion_wait_timeout(),
            Duration::from_secs(
                MAX_MIGRATION_COMPLETION_TIMEOUT_SECS + MIGRATION_COMPLETION_GRACE_SECS
            )
        );
    }
}
