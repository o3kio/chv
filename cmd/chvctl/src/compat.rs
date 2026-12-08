//! Control-plane build handshake (#856).
//!
//! Before a command talks to the control plane, chvctl asks the server for
//! its build identity (`GET /api/v1/version`) and compares it with its own.
//! This is discovery, not negotiation: a schema mismatch is refused unless
//! the operator explicitly allows it, and build skew is warned about
//! loudly. The handshake never masks the command's own connectivity errors.

use std::time::Duration;

use chv_common::build_info::{BuildInfo, API_SCHEMA_VERSION};

use crate::client::{BffClient, CliError};

/// The unauthenticated build identity probe (legacy `/api/v1` mount).
const VERSION_PATH: &str = "/api/v1/version";

/// A build probe must never stall a command: the server is local or on a
/// low-latency link, and the command that follows will surface a real
/// connectivity failure anyway.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The outcome of comparing the client build with the server build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Same schema, same version and commit.
    Match,
    /// Same schema, different version and/or commit: warn, keep going.
    DifferentBuild { server: BuildInfo },
    /// The server speaks a different major HTTP schema: refuse by default.
    IncompatibleSchema { server: BuildInfo },
    /// The server predates the endpoint, so compatibility cannot be verified.
    ServerTooOld,
    /// The probe failed (transport, parse, or server error).
    Unreachable(String),
}

/// Compare two builds.
///
/// Incompatibility is a major-schema difference only: within one major the
/// HTTP surface is additive by policy, so equal schema means compatible.
pub fn evaluate(client: &BuildInfo, server: &BuildInfo) -> Verdict {
    if server.api_schema != API_SCHEMA_VERSION {
        return Verdict::IncompatibleSchema {
            server: server.clone(),
        };
    }
    if server.version != client.version || server.commit != client.commit {
        return Verdict::DifferentBuild {
            server: server.clone(),
        };
    }
    Verdict::Match
}

/// Fetch the server build identity.
///
/// `Ok(None)` means the server answered 404: its build predates the
/// endpoint (#856), which is itself a skew signal. Every other failure is
/// returned to the caller.
pub async fn fetch_server_build(client: &BffClient) -> Result<Option<BuildInfo>, CliError> {
    match client.get_with_timeout(VERSION_PATH, PROBE_TIMEOUT).await {
        Ok(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| CliError::Parse(error.to_string())),
        Err(CliError::Api { status: 404, .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Run the handshake for a command that is about to talk to the server.
///
/// Transport/parse/server errors only warn: the command that follows is the
/// authoritative source of connectivity failures, and this probe must not
/// turn a transient probe failure into a hard error. A schema mismatch is
/// the one hard failure, unless `allow_mismatch` is set.
pub async fn enforce(
    client_info: &BuildInfo,
    client: &BffClient,
    allow_mismatch: bool,
) -> Result<(), CliError> {
    let server = match fetch_server_build(client).await {
        Ok(Some(server)) => server,
        Ok(None) => {
            eprintln!(
                "warning: the control plane does not expose {VERSION_PATH}; its build predates \
                 #856, so compatibility cannot be verified. This chvctl is {} (commit {}, \
                 build {}, channel {}). Upgrade the control plane to a build with the version \
                 probe.",
                client_info.version,
                client_info.commit,
                client_info.build_date,
                client_info.channel,
            );
            return Ok(());
        }
        Err(error) => {
            eprintln!(
                "warning: could not verify the control plane build ({error}). Continuing; the \
                 command will report any real connectivity failure."
            );
            return Ok(());
        }
    };

    match evaluate(client_info, &server) {
        Verdict::Match => Ok(()),
        Verdict::DifferentBuild { server } => {
            eprintln!(
                "warning: this chvctl build differs from the control plane build.\n  \
                 chvctl:        {} (commit {}, build {}, channel {})\n  \
                 control plane: {} (commit {}, build {}, channel {})",
                client_info.version,
                client_info.commit,
                client_info.build_date,
                client_info.channel,
                server.version,
                server.commit,
                server.build_date,
                server.channel,
            );
            Ok(())
        }
        Verdict::IncompatibleSchema { server } => {
            if allow_mismatch {
                eprintln!(
                    "warning: API schema mismatch allowed by --allow-version-mismatch.\n  \
                     chvctl:        schema {} (version {}, commit {})\n  \
                     control plane: schema {} (version {}, commit {})",
                    API_SCHEMA_VERSION,
                    client_info.version,
                    client_info.commit,
                    server.api_schema,
                    server.version,
                    server.commit,
                );
                return Ok(());
            }
            Err(CliError::VersionMismatch(format!(
                "chvctl speaks API schema {API_SCHEMA_VERSION} but the control plane speaks \
                 schema {} (version {}, commit {}). The server build may be incompatible; \
                 refusing to continue. Pass --allow-version-mismatch to override.",
                server.api_schema, server.version, server.commit,
            )))
        }
        // `evaluate` never produces these; `fetch_server_build` handles them
        // above. Warn honestly rather than panic if that ever changes.
        Verdict::ServerTooOld => {
            eprintln!(
                "warning: the control plane predates {VERSION_PATH}; compatibility cannot be \
                 verified."
            );
            Ok(())
        }
        Verdict::Unreachable(message) => {
            eprintln!("warning: could not verify the control plane build ({message}).");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> BuildInfo {
        BuildInfo::new("1.0.0", "aaaa1111", "2026-12-08", "stable")
    }

    #[test]
    fn identical_builds_match() {
        assert_eq!(evaluate(&client(), &client()), Verdict::Match);
    }

    #[test]
    fn same_schema_different_version_is_a_build_difference() {
        let server = BuildInfo::new("1.0.1", "aaaa1111", "2026-12-08", "stable");
        assert_eq!(
            evaluate(&client(), &server),
            Verdict::DifferentBuild { server }
        );
    }

    #[test]
    fn same_schema_different_commit_is_a_build_difference() {
        let server = BuildInfo::new("1.0.0", "bbbb2222", "2026-12-08", "stable");
        assert_eq!(
            evaluate(&client(), &server),
            Verdict::DifferentBuild { server }
        );
    }

    #[test]
    fn different_api_schema_is_incompatible() {
        let server = BuildInfo {
            api_schema: "v2".to_string(),
            ..client()
        };
        assert_eq!(
            evaluate(&client(), &server),
            Verdict::IncompatibleSchema { server }
        );
    }
}
