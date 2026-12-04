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
        let endpoint = match endpoint {
            // An explicit but empty endpoint is a configuration error, not
            // an invitation to fall back to ambient AWS_* redirection.
            Some(endpoint) => {
                validate_s3_endpoint(&endpoint)?;
                Some(endpoint)
            }
            None => {
                let endpoint =
                    non_empty_env("AWS_ENDPOINT_URL_S3").or_else(|| non_empty_env("AWS_ENDPOINT"));
                if let Some(endpoint) = &endpoint {
                    validate_s3_endpoint(endpoint)?;
                }
                endpoint
            }
        };

        // Credential chain: explicit config keys win; otherwise read the
        // standard AWS_* environment variables. The previous rust-s3 default
        // chain also consulted ~/.aws/credentials profiles and IMDS, and
        // object_store's from_env() followed the same SDK-style chain; both
        // are intentionally unsupported now. An S3 destination without
        // usable credentials fails here rather than falling back to network
        // credential discovery on the control-plane host.
        let session_token = non_empty_env("AWS_SESSION_TOKEN");
        let (access_key, secret_key) = match (non_empty(access_key), non_empty(secret_key)) {
            (Some(ak), Some(sk)) => (ak, sk),
            _ => match (
                non_empty_env("AWS_ACCESS_KEY_ID"),
                non_empty_env("AWS_SECRET_ACCESS_KEY"),
            ) {
                (Some(ak), Some(sk)) => (ak, sk),
                _ => {
                    return Err(ChvError::Internal {
                        reason: "S3 shipper requires credentials: set access_key/secret_key \
                                 (explicit config) or AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY; \
                                 IMDS and profile discovery are disabled"
                            .to_string(),
                    })
                }
            },
        };

        let credentials = Credentials::new(access_key, secret_key, session_token, None, "chv");

        let mut config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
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

/// Normalize an object key the way `object_store::path::Path` did: strip
/// leading/trailing separators and drop empty segments (`a//b` -> `a/b`).
fn normalize_key(remote_path: &str) -> String {
    remote_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

#[async_trait::async_trait]
impl BackupShipper for S3Shipper {
    async fn delete(&self, remote_path: &str) -> Result<(), ChvError> {
        let key = normalize_key(remote_path);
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
}
