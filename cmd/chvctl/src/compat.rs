//! Control-plane build handshake (#856).
//!
//! Before a command talks to the control plane, chvctl asks the server for
//! its build identity (`GET /api/v1/version`) and compares it with its own.
//! This is discovery, not negotiation: a schema mismatch is refused unless
//! the operator explicitly allows it, and build skew is warned about
//! loudly. The handshake never masks the command's own connectivity errors.

use std::time::Duration;

use chv_common::build_info::BuildInfo;

use crate::client::{BffClient, CliError};

/// The unauthenticated build identity probe for a major schema (legacy
/// `/api/v1` mount). Deriving the path from the schema keeps the per-major
/// model honest: a future v2 client probes `/api/v2/version` instead of
/// asking the v1 probe about its own compatibility.
fn version_path(schema: &str) -> String {
    format!("/api/{schema}/version")
}

/// A build probe must never stall a command: the server is local or on a
/// low-latency link, and the command that follows will surface a real
/// connectivity failure anyway.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The outcome of comparing the client build with the server build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Same schema, complete identity, same version and commit.
    Match,
    /// Same schema, different version and/or commit: warn, keep going.
    DifferentBuild { server: BuildInfo },
    /// The server speaks a different major HTTP schema on the same probe
    /// path: refuse by default.
    IncompatibleSchema { server: BuildInfo },
    /// Version or commit is empty or `"unknown"` on either side, so build
    /// completeness cannot be verified: warn, keep going.
    UnverifiedIdentity { server: BuildInfo },
}

/// Compare two builds.
///
/// Incompatibility is a major-schema difference on the same probe path:
/// each major has its own probe, so a v2 binary serves `/api/v2/version`
/// while `/api/v1/version` keeps reporting `"v1"` for v1 clients. Within
/// one major the HTTP surface is additive by policy, so equal schema means
/// compatible.
///
/// A build that did not embed Git metadata (a source tarball or Docker
/// build can report `commit = "unknown"`) is never reported as a match:
/// an incomplete identity cannot prove compatibility.
pub fn evaluate(client: &BuildInfo, server: &BuildInfo) -> Verdict {
    if server.api_schema != client.api_schema {
        return Verdict::IncompatibleSchema {
            server: server.clone(),
        };
    }
    if !has_complete_identity(client) || !has_complete_identity(server) {
        return Verdict::UnverifiedIdentity {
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

/// Version and commit both carry real build metadata.
fn has_complete_identity(info: &BuildInfo) -> bool {
    is_known(&info.version) && is_known(&info.commit)
}

fn is_known(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("unknown")
}

/// Fetch the server build identity.
///
/// `Ok(None)` means the server answered 404: the endpoint is not exposed
/// (an older build, a retired path, or a foreign/proxied server), which is
/// itself a skew signal. Every other failure is returned to the caller.
pub async fn fetch_server_build(
    client: &BffClient,
    schema: &str,
) -> Result<Option<BuildInfo>, CliError> {
    match client
        .get_with_timeout(&version_path(schema), PROBE_TIMEOUT)
        .await
    {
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
    let probe = version_path(&client_info.api_schema);
    let server = match fetch_server_build(client, &client_info.api_schema).await {
        Ok(Some(server)) => server,
        Ok(None) => {
            eprintln!(
                "warning: the server does not expose {probe} (404); compatibility cannot \
                 be verified. This chvctl is {} (commit {}, build {}, channel {}). Check the \
                 server URL and version, or upgrade the control plane to a build with the \
                 version probe. If this chvctl speaks a newer API major, the server may not \
                 support it yet; use a matching client/control-plane pair.",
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
        Verdict::UnverifiedIdentity { server } => {
            eprintln!(
                "warning: build identity is incomplete, so compatibility cannot be verified.\n  \
                 chvctl:        {} (commit {}, build {}, channel {})\n  \
                 control plane: {} (commit {}, build {}, channel {})\n  \
                 An empty or \"unknown\" version/commit usually means the build did not embed \
                 Git metadata (for example a source tarball or Docker build).",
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
                    client_info.api_schema,
                    client_info.version,
                    client_info.commit,
                    server.api_schema,
                    server.version,
                    server.commit,
                );
                return Ok(());
            }
            Err(CliError::VersionMismatch(format!(
                "chvctl speaks API schema {} but {probe} reported schema {} (version {}, \
                 commit {}). A mismatch on the same probe path indicates a misconfigured alias \
                 or proxy, or an incompatible build; refusing to continue. Pass \
                 --allow-version-mismatch to override.",
                client_info.api_schema, server.api_schema, server.version, server.commit,
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_common::build_info::API_SCHEMA_VERSION;

    fn client() -> BuildInfo {
        BuildInfo::new("1.0.0", "aaaa1111", "2026-12-08", "stable")
    }

    #[test]
    fn identical_complete_builds_match() {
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

    /// Per-path probes: a v2 client talking to the v2 probe path matches a
    /// v2 server even though the binary's default constant is `v1`.
    #[test]
    fn same_non_default_schema_matches_per_probe_path() {
        let v2_client = BuildInfo {
            api_schema: "v2".to_string(),
            ..client()
        };
        assert_eq!(evaluate(&v2_client, &v2_client), Verdict::Match);
    }

    #[test]
    fn unknown_client_and_server_are_unverified() {
        let server = BuildInfo::unknown();
        assert_eq!(
            evaluate(&BuildInfo::unknown(), &server),
            Verdict::UnverifiedIdentity { server }
        );
    }

    #[test]
    fn unknown_server_is_unverified_with_a_known_client() {
        let server = BuildInfo::unknown();
        assert_eq!(
            evaluate(&client(), &server),
            Verdict::UnverifiedIdentity { server }
        );
    }

    #[test]
    fn unknown_client_is_unverified_with_a_known_server() {
        let server = client();
        assert_eq!(
            evaluate(&BuildInfo::unknown(), &server),
            Verdict::UnverifiedIdentity { server }
        );
    }

    #[test]
    fn empty_commit_is_unverified() {
        let server = BuildInfo::new("1.0.0", "", "2026-12-08", "stable");
        assert_eq!(
            evaluate(&client(), &server),
            Verdict::UnverifiedIdentity { server }
        );
    }

    #[test]
    fn case_and_whitespace_unknown_sentinels_are_unverified() {
        for sentinel in ["Unknown", "UNKNOWN", " unknown ", "\tunknown\n"] {
            let server = BuildInfo::new("1.0.0", sentinel, "2026-12-08", "stable");
            assert_eq!(
                evaluate(&client(), &server),
                Verdict::UnverifiedIdentity { server },
                "sentinel {sentinel:?} must not count as a complete identity"
            );
        }
    }

    // --- End-to-end probe tests against a real local TCP server. ---

    async fn spawn_server(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("test listener address");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("test server");
        });
        format!("http://{addr}")
    }

    fn version_route(info: BuildInfo) -> axum::Router {
        axum::Router::new().route(
            &version_path(API_SCHEMA_VERSION),
            axum::routing::get(move || {
                let info = info.clone();
                async move { axum::Json(info) }
            }),
        )
    }

    #[tokio::test]
    async fn fetch_and_enforce_accept_a_matching_build() {
        let info = client();
        let bff = BffClient::new(spawn_server(version_route(info.clone())).await, None);

        let fetched = fetch_server_build(&bff, API_SCHEMA_VERSION)
            .await
            .expect("healthy probe succeeds");
        assert_eq!(fetched, Some(info.clone()));
        assert!(enforce(&info, &bff, false).await.is_ok());
    }

    #[tokio::test]
    async fn fetch_treats_404_as_absent_and_enforce_warns_then_continues() {
        let bff = BffClient::new(spawn_server(axum::Router::new()).await, None);

        assert!(matches!(
            fetch_server_build(&bff, API_SCHEMA_VERSION).await,
            Ok(None)
        ));
        assert!(enforce(&client(), &bff, false).await.is_ok());
    }

    #[tokio::test]
    async fn fetch_parses_malformed_json_as_an_error_and_enforce_continues() {
        let app = axum::Router::new().route(
            &version_path(API_SCHEMA_VERSION),
            axum::routing::get(|| async { (axum::http::StatusCode::OK, "not json") }),
        );
        let bff = BffClient::new(spawn_server(app).await, None);

        let error = fetch_server_build(&bff, API_SCHEMA_VERSION)
            .await
            .expect_err("malformed body is a parse error");
        assert!(matches!(error, CliError::Parse(_)));
        assert!(enforce(&client(), &bff, false).await.is_ok());
    }

    #[tokio::test]
    async fn enforce_refuses_a_schema_mismatch_unless_allowed() {
        let server = BuildInfo {
            api_schema: "v2".to_string(),
            ..BuildInfo::new("9.9.9", "deadbeef", "2026-12-08", "stable")
        };
        let bff = BffClient::new(spawn_server(version_route(server)).await, None);

        let error = enforce(&client(), &bff, false)
            .await
            .expect_err("schema mismatch is refused");
        assert!(matches!(error, CliError::VersionMismatch(_)));
        assert!(enforce(&client(), &bff, true).await.is_ok());
    }
}
