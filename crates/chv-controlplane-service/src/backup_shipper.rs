use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use chv_errors::ChvError;
use tracing::{info, warn};

/// Abstraction over backup artifact shipping targets.
#[async_trait::async_trait]
pub trait BackupShipper: Send + Sync {
    /// Delete a remote artifact.
    async fn delete(&self, remote_path: &str) -> Result<(), ChvError>;
}

// ── Null Shipper (dev/testing) ─────────────────────────────────────────────

pub struct NullShipper;

#[async_trait::async_trait]
impl BackupShipper for NullShipper {
    async fn delete(&self, _remote_path: &str) -> Result<(), ChvError> {
        Ok(())
    }
}

// ── NFS Shipper ────────────────────────────────────────────────────────────

pub struct NfsShipper;

impl NfsShipper {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl BackupShipper for NfsShipper {
    async fn delete(&self, remote_path: &str) -> Result<(), ChvError> {
        match tokio::fs::remove_file(remote_path).await {
            Ok(()) => {
                info!(path = %remote_path, "NFS shipper: deleted artifact");
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ChvError::Internal {
                reason: format!("NFS shipper delete failed: {e}"),
            }),
        }
    }
}

// ── S3 Shipper ─────────────────────────────────────────────────────────────

/// S3-compatible backup artifact shipper (retention deletes), backed by
/// `aws-sdk-s3` (AWS-maintained, sigv4-signed).
///
/// Replaces the previous `rust-s3` implementation (issue #177): rust-s3
/// 0.37 pinned `quick-xml` 0.38.4, which carries RUSTSEC-2026-0194 and
/// RUSTSEC-2026-0195 (fixed in quick-xml >= 0.41). The only S3 operation
/// CHV performs is deleting shipped backup artifacts during retention
/// cleanup, so this client exposes nothing beyond a single-object delete.
/// It also replaces the short-lived `object_store` backend, whose
/// `humantime` dependency carries RUSTSEC-2026-0542 (#756).
pub struct S3Shipper {
    bucket_name: String,
    client: aws_sdk_s3::Client,
}

impl S3Shipper {
    pub fn new(
        bucket: String,
        region: String,
        endpoint: Option<String>,
        access_key: Option<String>,
        secret_key: Option<String>,
    ) -> Result<Self, ChvError> {
        // Endpoint resolution: explicit config wins, then the standard
        // AWS_ENDPOINT_URL_S3 / AWS_ENDPOINT variables. Because retention
        // cleanup issues destructive DELETEs, operators should treat those
        // variables as authoritative redirection, not ambient noise — do not
        // set them host-wide for unrelated tooling on a CHV control-plane
        // host. Validate the selected endpoint up front so a malformed
        // destination is reported even when credentials are also missing.
        let endpoint = resolve_endpoint(endpoint, non_empty_env)?;

        // Credential chain: explicit config keys win; otherwise read the
        // standard AWS_* environment variables. The previous rust-s3 and
        // object_store backends also performed network credential discovery
        // (IMDS/EC2 instance roles, ECS task roles, EKS pod identity, web
        // identity/IRSA) and consulted ~/.aws profiles. Those are
        // intentionally unsupported now: an S3 destination without usable
        // static credentials fails at construction instead of silently
        // signing destructive DELETEs with ambient host credentials.
        let (access_key, secret_key, session_token) =
            resolve_credentials(access_key, secret_key, non_empty_env)?;

        let credentials = Credentials::new(access_key, secret_key, session_token, None, "chv");

        let mut config = aws_sdk_s3::Config::builder()
            // Pin the SDK behavior version instead of `latest()` so a
            // `cargo update` cannot silently change retry/timeout semantics.
            // Bump deliberately when adopting a newer aws-sdk-s3.
            .behavior_version(BehaviorVersion::v2026_11_17())
            .region(Region::new(region))
            .credentials_provider(credentials)
            // object_store always used path-style addressing, including for
            // the default AWS endpoint (`https://s3.{region}.amazonaws.com/
            // {bucket}`). Keep that wire behavior: buckets whose names
            // contain dots would otherwise fail TLS hostname verification
            // under virtual-hosted addressing, and some S3-compatible
            // providers only implement path-style.
            .force_path_style(true);

        if let Some(endpoint) = &endpoint {
            // Plain-http endpoints (e.g. a local MinIO) are accepted as-is
            // by the SDK when supplied via `endpoint_url`.
            config = config.endpoint_url(endpoint);
        }

        let client = aws_sdk_s3::Client::from_conf(config.build());

        Ok(Self {
            bucket_name: bucket,
            client,
        })
    }
}

/// Return the value if it is present and non-empty.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

/// Read an environment variable, treating empty values as unset.
fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().and_then(|v| non_empty(Some(v)))
}

/// Resolve the S3 endpoint: explicit configuration wins over ambient AWS
/// redirection. An explicitly supplied empty value is a configuration error,
/// not a request to consult the environment.
fn resolve_endpoint(
    endpoint: Option<String>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, ChvError> {
    let endpoint = match endpoint {
        Some(endpoint) => Some(endpoint),
        None => env("AWS_ENDPOINT_URL_S3").or_else(|| env("AWS_ENDPOINT")),
    };

    if let Some(endpoint) = &endpoint {
        // Validate at the construction boundary, not only at the
        // `shipper_from_destination` call site: every path that constructs
        // an S3 client must reject a malformed endpoint before it reaches
        // the HTTP client (#677).
        validate_s3_endpoint(endpoint)?;
    }

    Ok(endpoint)
}

/// Resolve static S3 credentials. Explicit configuration wins; otherwise the
/// standard static `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` pair is
/// used. Deliberately no IMDS/ECS/EKS/web-identity/profile discovery: a
/// destructive DELETE must not silently inherit ambient host credentials.
fn resolve_credentials(
    access_key: Option<String>,
    secret_key: Option<String>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(String, String, Option<String>), ChvError> {
    let pair = match (non_empty(access_key), non_empty(secret_key)) {
        (Some(ak), Some(sk)) => Some((ak, sk)),
        _ => match (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
            (Some(ak), Some(sk)) => Some((ak, sk)),
            _ => None,
        },
    };

    let (access_key, secret_key) = pair.ok_or_else(|| ChvError::Internal {
        reason: "S3 shipper requires credentials: set access_key/secret_key \
                 (explicit config) or AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY; \
                 IMDS, ECS/EKS, web-identity, and profile discovery are disabled"
            .to_string(),
    })?;

    Ok((access_key, secret_key, env("AWS_SESSION_TOKEN")))
}

/// Normalize an object key the way `object_store::path::Path` did: strip
/// leading/trailing separators and drop empty segments (`a//b` -> `a/b`).
/// Reject `.`/`..` segments: object_store percent-encoded them so an
/// intermediary could not path-normalize a DELETE onto a different object;
/// the SDK does not, so refuse them instead of risking the wrong key.
fn normalize_key(remote_path: &str) -> Result<String, ChvError> {
    let mut segments = Vec::new();
    for segment in remote_path.split('/').filter(|segment| !segment.is_empty()) {
        if segment == "." || segment == ".." {
            return Err(ChvError::Internal {
                reason: format!(
                    "S3 delete failed: refusing key with '.' or '..' segment: {remote_path}"
                ),
            });
        }
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

#[async_trait::async_trait]
impl BackupShipper for S3Shipper {
    async fn delete(&self, remote_path: &str) -> Result<(), ChvError> {
        let key = normalize_key(remote_path)?;
        if key.is_empty() {
            return Err(ChvError::Internal {
                reason: "S3 delete failed: empty object key".to_string(),
            });
        }

        match self
            .client
            .delete_object()
            .bucket(&self.bucket_name)
            .key(&key)
            .send()
            .await
        {
            Ok(_) => {
                info!(
                    key = %remote_path,
                    bucket = %self.bucket_name,
                    "S3 shipper: deleted artifact"
                );
                Ok(())
            }
            Err(e) => {
                warn!(key = %remote_path, error = %e, "S3 shipper: delete failed");
                Err(ChvError::Internal {
                    reason: format!("S3 delete failed: {e}"),
                })
            }
        }
    }
}

/// ASCII characters that the underlying HTTP URI parser rejects.
/// `url::Url::parse` accepts most of them by percent-encoding, so they must
/// be rejected explicitly: the raw endpoint string is what reaches the S3
/// client, not the normalized URL.
const URI_ILLEGAL_CHARS: &[char] = &['"', '<', '>', '\\', '^', '`', '{', '|', '}'];

/// Validate an operator-supplied S3 endpoint before it reaches the S3 client.
///
/// A malformed value (e.g. one containing a space) must not reach the HTTP
/// request builder, where it can panic inside the `http`/`url` parsers
/// (`InvalidUriChar`) instead of returning an error (#677). A typo in a
/// backup destination must surface as a normal configuration error so
/// retention keeps the row for an operator to fix.
fn validate_s3_endpoint(endpoint: &str) -> Result<(), ChvError> {
    let reject = |detail: String| ChvError::InvalidArgument {
        field: "destination".to_string(),
        reason: format!("invalid S3 endpoint '{endpoint}': {detail}"),
    };

    if let Some(c) = endpoint.chars().find(|c| {
        c.is_control() || c.is_whitespace() || !c.is_ascii() || URI_ILLEGAL_CHARS.contains(c)
    }) {
        return Err(reject(format!(
            "contains character {c:?}, which is not allowed in a URL"
        )));
    }

    let parsed =
        url::Url::parse(endpoint).map_err(|e| reject(format!("not an absolute URL: {e}")))?;

    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(reject(format!(
                "unsupported scheme '{scheme}': expected http or https"
            )))
        }
    }

    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(reject("missing host".to_string()));
    }

    Ok(())
}

/// Convenience constructor that builds a shipper from a destination string.
///
/// Supported formats:
/// - `s3://bucket/prefix?region=us-east-1&endpoint=http://localhost:9000`
/// - `nfs:///mnt/backups`
/// - `null`
pub fn shipper_from_destination(
    destination: &str,
    access_key: Option<String>,
    secret_key: Option<String>,
) -> Result<Box<dyn BackupShipper>, ChvError> {
    if destination.eq_ignore_ascii_case("null") {
        return Ok(Box::new(NullShipper));
    }

    if destination.starts_with("nfs://") || destination.starts_with("nfs+") {
        return Ok(Box::new(NfsShipper::new()));
    }

    if let Some(rest) = destination.strip_prefix("s3://") {
        let mut parts = rest.splitn(2, '/');
        let bucket = parts.next().unwrap_or("").to_string();
        let remainder = parts.next().unwrap_or("");

        let (_prefix, query) = if let Some(qidx) = remainder.find('?') {
            (&remainder[..qidx], &remainder[qidx + 1..])
        } else {
            (remainder, "")
        };

        let mut region = "us-east-1".to_string();
        let mut endpoint = None;
        for pair in query.split('&') {
            let mut kv = pair.splitn(2, '=');
            if let (Some(k), Some(v)) = (kv.next(), kv.next()) {
                match k {
                    "region" => region = v.to_string(),
                    "endpoint" => endpoint = Some(v.to_string()),
                    _ => {}
                }
            }
        }

        if let Some(endpoint) = endpoint.as_deref() {
            // `S3Shipper::new` validates the endpoint before the S3 client
            // sees it; malformed endpoints must return an error rather than
            // reaching the HTTP parser (#677). Kept here as an explicit
            // fail-fast so the error is attributed to the destination before
            // bucket/credential parsing.
            validate_s3_endpoint(endpoint)?;
        }

        return Ok(Box::new(S3Shipper::new(
            bucket, region, endpoint, access_key, secret_key,
        )?));
    }

    Err(ChvError::InvalidArgument {
        field: "destination".to_string(),
        reason: format!(
            "unsupported backup destination '{}': expected s3://, nfs://, or null",
            destination
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_nfs_shipper_delete_handles_not_found() {
        let dst_dir = tempfile::tempdir().unwrap();
        let shipper = NfsShipper::new();

        let missing = dst_dir.path().join("does-not-exist.backup");
        // Should not error when file is already gone
        shipper.delete(missing.to_str().unwrap()).await.unwrap();
    }

    #[tokio::test]
    async fn test_nfs_shipper_delete_removes_file() {
        let dst_dir = tempfile::tempdir().unwrap();
        let shipper = NfsShipper::new();

        let file = dst_dir.path().join("to-delete.backup");
        std::fs::write(&file, b"x").unwrap();
        assert!(file.exists());

        shipper.delete(file.to_str().unwrap()).await.unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn test_shipper_from_destination_null() {
        let shipper = shipper_from_destination("null", None, None).unwrap();
        // Type erasure means we can only verify it doesn't panic and implements BackupShipper.
        let _ = shipper; // compilation check
    }

    #[test]
    fn test_shipper_from_destination_nfs() {
        let shipper = shipper_from_destination("nfs:///mnt/backups", None, None).unwrap();
        let _ = shipper;
    }

    #[test]
    fn test_shipper_from_destination_s3_parses_bucket_and_prefix() {
        // We can't actually construct S3Shipper without valid credentials/network,
        // but we can verify the parser by checking it returns Ok for well-formed URLs.
        let result = shipper_from_destination(
            "s3://my-bucket/backups?region=us-west-2&endpoint=http://localhost:9000",
            Some("ak".into()),
            Some("sk".into()),
        );
        assert!(
            result.is_ok(),
            "S3 shipper construction failed: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_shipper_from_destination_rejects_invalid() {
        let result = shipper_from_destination("ftp://host/path", None, None);
        assert!(matches!(result, Err(ChvError::InvalidArgument { .. })));
    }

    #[test]
    fn test_shipper_from_destination_rejects_malformed_s3_endpoint() {
        // Regression for #677: these previously reached the HTTP URI parser,
        // which panicked (InvalidUriChar) instead of returning an error.
        for endpoint in [
            "",
            "not a url",
            "http://",
            "ftp://host",
            "http://127.0.0.1:9000/backups dir",
        ] {
            let destination = format!("s3://bucket/prefix?endpoint={endpoint}");
            match shipper_from_destination(
                &destination,
                Some("ak".to_string()),
                Some("sk".to_string()),
            ) {
                Err(ChvError::InvalidArgument { field, reason }) => {
                    assert_eq!(field, "destination");
                    assert!(
                        reason.contains(&format!("'{endpoint}'")),
                        "reason must name the offending endpoint {endpoint:?}: {reason}"
                    );
                }
                other => panic!(
                    "expected InvalidArgument for endpoint {endpoint:?}, got {:?}",
                    other.map(|_| "Ok(shipper)")
                ),
            }
        }
    }

    #[test]
    fn test_s3_shipper_new_validates_endpoint_at_construction_boundary() {
        // Defense in depth for #677: validation inside the constructor, not
        // only in `shipper_from_destination`, so a future in-crate caller
        // cannot hand the HTTP client a panicking endpoint. An explicit
        // empty endpoint is rejected rather than treated as "unset" and
        // silently replaced by ambient AWS_* redirection.
        for endpoint in ["not a url", ""] {
            let result = S3Shipper::new(
                "bucket".to_string(),
                "us-east-1".to_string(),
                Some(endpoint.to_string()),
                None,
                None,
            );
            match result {
                Err(ChvError::InvalidArgument { field, .. }) => assert_eq!(field, "destination"),
                Err(other) => panic!("unexpected error for {endpoint:?}: {other}"),
                Ok(_) => panic!("malformed endpoint {endpoint:?} must be rejected"),
            }
        }
    }

    #[test]
    fn test_shipper_from_destination_accepts_http_and_https_endpoints() {
        // Construction is local (no network call); only the parsed config is
        // handed to the S3 client.
        for endpoint in ["http://127.0.0.1:9000", "https://s3.example.com"] {
            let destination = format!("s3://bucket/prefix?endpoint={endpoint}");
            let result = shipper_from_destination(
                &destination,
                Some("ak".to_string()),
                Some("sk".to_string()),
            );
            assert!(
                result.is_ok(),
                "valid endpoint {endpoint:?} was rejected: {:?}",
                result.err()
            );
        }
    }

    fn env_from<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn test_resolve_endpoint_precedence() {
        let env = env_from(&[
            ("AWS_ENDPOINT_URL_S3", "https://service.example"),
            ("AWS_ENDPOINT", "https://generic.example"),
        ]);

        assert_eq!(
            resolve_endpoint(None, env).expect("env endpoint"),
            Some("https://service.example".to_string()),
            "AWS_ENDPOINT_URL_S3 must win over AWS_ENDPOINT"
        );

        let env = env_from(&[("AWS_ENDPOINT", "https://generic.example")]);
        assert_eq!(
            resolve_endpoint(None, env).expect("generic env endpoint"),
            Some("https://generic.example".to_string())
        );

        // Explicit configuration (including empty values) must not fall back
        // to ambient AWS_* redirection.
        let env = env_from(&[("AWS_ENDPOINT_URL_S3", "https://ambient.example")]);
        assert_eq!(
            resolve_endpoint(Some("https://explicit.example".to_string()), env)
                .expect("explicit endpoint"),
            Some("https://explicit.example".to_string())
        );

        let env = env_from(&[("AWS_ENDPOINT_URL_S3", "https://ambient.example")]);
        assert!(resolve_endpoint(Some(String::new()), env).is_err());
    }

    #[test]
    fn test_resolve_credentials_precedence_and_missing() {
        let env = env_from(&[
            ("AWS_ACCESS_KEY_ID", "env-ak"),
            ("AWS_SECRET_ACCESS_KEY", "env-sk"),
            ("AWS_SESSION_TOKEN", "env-token"),
        ]);

        assert_eq!(
            resolve_credentials(Some("ak".into()), Some("sk".into()), env)
                .expect("explicit credentials"),
            (
                "ak".to_string(),
                "sk".to_string(),
                Some("env-token".to_string())
            )
        );

        // A partial explicit pair falls back to the environment pair, as the
        // previous from_env()-seeded builder did.
        let env = env_from(&[
            ("AWS_ACCESS_KEY_ID", "env-ak"),
            ("AWS_SECRET_ACCESS_KEY", "env-sk"),
        ]);
        assert_eq!(
            resolve_credentials(Some("ak".into()), None, env).expect("env credentials"),
            ("env-ak".to_string(), "env-sk".to_string(), None)
        );

        let env = env_from(&[]);
        assert!(resolve_credentials(None, None, env).is_err());
        assert!(resolve_credentials(Some("ak".into()), None, env_from(&[])).is_err());
    }

    #[test]
    fn test_normalize_key_matches_object_store_and_rejects_dot_segments() {
        assert_eq!(
            normalize_key("backups//node/artifact.db").unwrap(),
            "backups/node/artifact.db"
        );
        assert_eq!(
            normalize_key("/backups/node/artifact.db/").unwrap(),
            "backups/node/artifact.db"
        );
        assert!(normalize_key("").unwrap().is_empty());
        assert!(normalize_key("backups/../artifact.db").is_err());
        assert!(normalize_key("backups/./artifact.db").is_err());
    }
}
