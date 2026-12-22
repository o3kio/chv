use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::client::CliError;

/// Default BFF URL kept for backward compatibility when no server is
/// configured by flag, environment, profile, or config file.
pub const DEFAULT_SERVER_URL: &str = "http://localhost:8080";
pub const ENV_SERVER: &str = "CHVCTL_SERVER";
pub const ENV_TOKEN: &str = "CHVCTL_TOKEN";
pub const ENV_CA_CERT: &str = "CHVCTL_CA_CERT";

#[derive(Deserialize, Default, Clone, PartialEq, Eq)]
pub struct Config {
    pub server_url: Option<String>,
    pub token: Option<String>,
    pub ca_cert: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

#[derive(Deserialize, Default, Clone, PartialEq, Eq)]
pub struct Profile {
    pub server_url: Option<String>,
    pub token: Option<String>,
    pub ca_cert: Option<String>,
}

/// Command-line overrides relevant to connection configuration.
#[derive(Default, Clone)]
pub struct Overrides {
    pub server: Option<String>,
    pub token: Option<String>,
    pub ca_cert: Option<String>,
    pub profile: Option<String>,
}

/// Never render a token into logs/diagnostics/debug output.
fn redacted_token(token: &Option<String>) -> Option<&'static str> {
    token.as_ref().map(|_| "<redacted>")
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("server_url", &self.server_url)
            .field("token", &redacted_token(&self.token))
            .field("ca_cert", &self.ca_cert)
            .field("profiles", &self.profiles)
            .finish()
    }
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("server_url", &self.server_url)
            .field("token", &redacted_token(&self.token))
            .field("ca_cert", &self.ca_cert)
            .finish()
    }
}

impl fmt::Debug for Overrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Overrides")
            .field("server", &self.server)
            .field("token", &redacted_token(&self.token))
            .field("ca_cert", &self.ca_cert)
            .field("profile", &self.profile)
            .finish()
    }
}

/// Resolved connection settings after applying precedence:
/// CLI flag > environment variable > selected profile > top-level config >
/// stored credentials (token only) > default server URL.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub server_url: String,
    /// True when no source configured the server URL and the backward-compatible
    /// default was used (main prints a stderr hint in that case).
    pub server_url_defaulted: bool,
    pub token: Option<String>,
    pub ca_cert: Option<PathBuf>,
}

impl fmt::Debug for ResolvedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedConfig")
            .field("server_url", &self.server_url)
            .field("server_url_defaulted", &self.server_url_defaulted)
            .field("token", &redacted_token(&self.token))
            .field("ca_cert", &self.ca_cert)
            .finish()
    }
}

fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("chvctl")
}

fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

fn credentials_path() -> PathBuf {
    config_dir().join("credentials")
}

/// Load the chvctl config file. A missing file keeps the historical default
/// configuration; read and parse failures are surfaced as startup errors so a
/// typo or unreadable file cannot silently fall back to the default server.
pub fn load() -> Result<Config, CliError> {
    load_config_at(&config_path())
}

fn load_config_at(path: &Path) -> Result<Config, CliError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(error) => {
            return Err(CliError::Io(format!(
                "failed to read chvctl config {}: {error}",
                path.display()
            )));
        }
    };
    parse_config(&content).map_err(|error| {
        CliError::Parse(format!(
            "failed to parse chvctl config {}: {error}",
            path.display()
        ))
    })
}

fn parse_config(content: &str) -> Result<Config, toml::de::Error> {
    toml::from_str(content)
}

pub fn load_credentials() -> Option<String> {
    load_credentials_at(&credentials_path())
}

fn load_credentials_at(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save_credentials(token: &str) -> Result<(), String> {
    save_credentials_at(&config_dir(), token)
}

fn save_credentials_at(dir: &Path, token: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    fs::create_dir_all(dir).map_err(|e| format!("failed to create config dir: {e}"))?;
    let path = dir.join("credentials");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create(true)
        .truncate(true)
        .open(&path)
        .map_err(|e| format!("failed to save credentials: {e}"))?;
    file.write_all(token.as_bytes())
        .map_err(|e| format!("failed to save credentials: {e}"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("failed to set credentials permissions: {e}"))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Resolve effective configuration using an injectable environment reader so
/// precedence is unit-testable without mutating process environment.
pub fn resolve(
    config: &Config,
    overrides: Overrides,
    env: impl Fn(&str) -> Option<String>,
    stored_credentials: Option<String>,
) -> Result<ResolvedConfig, CliError> {
    let selected_profile = match non_empty(overrides.profile) {
        Some(name) => {
            let profile = config.profiles.get(&name).ok_or_else(|| {
                CliError::Usage(format!(
                    "profile '{name}' was not found in the chvctl config file"
                ))
            })?;
            Some(profile)
        }
        None => None,
    };

    let cli_server = non_empty(overrides.server);
    let env_server = non_empty(env(ENV_SERVER));
    let profile_server = selected_profile.and_then(|p| non_empty(p.server_url.clone()));
    let config_server = non_empty(config.server_url.clone());
    let configured_server = cli_server
        .or(env_server)
        .or(profile_server)
        .or(config_server);
    let (server_url, server_url_defaulted) = match configured_server {
        Some(url) => (url, false),
        None => (DEFAULT_SERVER_URL.to_string(), true),
    };

    let cli_ca = non_empty(overrides.ca_cert);
    let env_ca = non_empty(env(ENV_CA_CERT));
    let profile_ca = selected_profile.and_then(|p| non_empty(p.ca_cert.clone()));
    let config_ca = non_empty(config.ca_cert.clone());
    let ca_cert = cli_ca
        .or(env_ca)
        .or(profile_ca)
        .or(config_ca)
        .map(PathBuf::from);

    let cli_token = non_empty(overrides.token);
    let env_token = non_empty(env(ENV_TOKEN));
    let profile_token = selected_profile.and_then(|p| non_empty(p.token.clone()));
    let config_token = non_empty(config.token.clone());
    let token = cli_token
        .or(env_token)
        .or(profile_token)
        .or(config_token)
        .or_else(|| non_empty(stored_credentials));

    Ok(ResolvedConfig {
        server_url,
        server_url_defaulted,
        token,
        ca_cert,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn sample_config() -> Config {
        parse_config(
            r#"
server_url = "http://config.example:8080"
token = "config-token"
ca_cert = "/etc/chv/config-ca.pem"

[profiles.staging]
server_url = "https://staging.example:8443"
token = "staging-token"
ca_cert = "/etc/chv/staging-ca.pem"

[profiles.prod]
server_url = "https://prod.example:8443"
"#,
        )
        .expect("sample config parses")
    }

    #[test]
    fn default_server_is_used_when_nothing_is_configured() {
        let resolved = resolve(&Config::default(), Overrides::default(), |_| None, None).unwrap();
        assert_eq!(resolved.server_url, DEFAULT_SERVER_URL);
        assert!(resolved.server_url_defaulted);
        assert_eq!(resolved.token, None);
        assert_eq!(resolved.ca_cert, None);
    }

    #[test]
    fn profile_supplies_server_token_and_ca_cert() {
        let resolved = resolve(
            &sample_config(),
            Overrides {
                profile: Some("staging".to_string()),
                ..Overrides::default()
            },
            |_| None,
            None,
        )
        .unwrap();
        assert_eq!(resolved.server_url, "https://staging.example:8443");
        assert!(!resolved.server_url_defaulted);
        assert_eq!(resolved.token.as_deref(), Some("staging-token"));
        assert_eq!(
            resolved.ca_cert,
            Some(PathBuf::from("/etc/chv/staging-ca.pem"))
        );
    }

    #[test]
    fn environment_overrides_profile_and_config() {
        let env = env_map(&[
            (ENV_SERVER, "https://env.example:9443"),
            (ENV_TOKEN, "env-token"),
            (ENV_CA_CERT, "/etc/chv/env-ca.pem"),
        ]);
        let resolved = resolve(
            &sample_config(),
            Overrides {
                profile: Some("staging".to_string()),
                ..Overrides::default()
            },
            |name| env.get(name).cloned(),
            None,
        )
        .unwrap();
        assert_eq!(resolved.server_url, "https://env.example:9443");
        assert_eq!(resolved.token.as_deref(), Some("env-token"));
        assert_eq!(resolved.ca_cert, Some(PathBuf::from("/etc/chv/env-ca.pem")));
    }

    #[test]
    fn cli_flags_override_environment_profile_and_config() {
        let env = env_map(&[
            (ENV_SERVER, "https://env.example:9443"),
            (ENV_TOKEN, "env-token"),
            (ENV_CA_CERT, "/etc/chv/env-ca.pem"),
        ]);
        let resolved = resolve(
            &sample_config(),
            Overrides {
                server: Some("https://cli.example:7443".to_string()),
                token: Some("cli-token".to_string()),
                ca_cert: Some("/etc/chv/cli-ca.pem".to_string()),
                profile: Some("staging".to_string()),
            },
            |name| env.get(name).cloned(),
            Some("stored-token".to_string()),
        )
        .unwrap();
        assert_eq!(resolved.server_url, "https://cli.example:7443");
        assert_eq!(resolved.token.as_deref(), Some("cli-token"));
        assert_eq!(resolved.ca_cert, Some(PathBuf::from("/etc/chv/cli-ca.pem")));
    }

    #[test]
    fn top_level_config_and_stored_credentials_are_fallbacks() {
        let resolved = resolve(
            &sample_config(),
            Overrides::default(),
            |_| None,
            Some("stored-token".to_string()),
        )
        .unwrap();
        assert_eq!(resolved.server_url, "http://config.example:8080");
        assert_eq!(resolved.token.as_deref(), Some("config-token"));
        assert_eq!(
            resolved.ca_cert,
            Some(PathBuf::from("/etc/chv/config-ca.pem"))
        );

        let no_config_token = Config {
            server_url: Some("http://config.example:8080".to_string()),
            ..Config::default()
        };
        let resolved = resolve(
            &no_config_token,
            Overrides::default(),
            |_| None,
            Some("stored-token".to_string()),
        )
        .unwrap();
        assert_eq!(resolved.token.as_deref(), Some("stored-token"));
    }

    #[test]
    fn unknown_profile_is_a_usage_error() {
        let error = resolve(
            &sample_config(),
            Overrides {
                profile: Some("missing".to_string()),
                ..Overrides::default()
            },
            |_| None,
            None,
        )
        .expect_err("missing profile must fail");
        assert!(error.to_string().contains("profile 'missing'"), "{error}");
    }

    #[test]
    fn credentials_round_trip_overwrites_and_is_owner_private() {
        // Regression: `OpenOptions` without `.write(true)` cannot create or
        // truncate — std rejects the combination with "creating or
        // truncating a file requires write or append access", so
        // `chvctl login` failed after a successful API login on every
        // invocation.
        let dir = tempfile::tempdir().unwrap();
        save_credentials_at(dir.path(), "first-token").unwrap();
        assert_eq!(
            load_credentials_at(&dir.path().join("credentials")).as_deref(),
            Some("first-token")
        );

        // Re-login overwrites the previous token rather than appending.
        save_credentials_at(dir.path(), "second-token").unwrap();
        assert_eq!(
            load_credentials_at(&dir.path().join("credentials")).as_deref(),
            Some("second-token")
        );

        let mode = fs::metadata(dir.path().join("credentials"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn missing_config_file_defaults_but_malformed_or_unreadable_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        assert_eq!(
            load_config_at(&missing).expect("missing config is default"),
            Config::default()
        );

        let malformed = dir.path().join("malformed.toml");
        fs::write(&malformed, "not = [valid toml").unwrap();
        let error = load_config_at(&malformed).expect_err("malformed TOML must fail loudly");
        let message = error.to_string();
        assert!(
            message.contains("failed to parse chvctl config"),
            "{message}"
        );
        assert!(
            message.contains(&malformed.display().to_string()),
            "{message}"
        );

        // A directory is reliably unreadable as a file even when tests run as
        // root (chmod 000 does not stop root), without platform-specific ACLs.
        let unreadable = dir.path().join("config-dir");
        fs::create_dir(&unreadable).unwrap();
        let error = load_config_at(&unreadable).expect_err("unreadable config must fail loudly");
        let message = error.to_string();
        assert!(
            message.contains("failed to read chvctl config"),
            "{message}"
        );
    }

    #[test]
    fn debug_output_redacts_tokens_everywhere() {
        let config = sample_config();
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("config-token"), "{rendered}");
        assert!(!rendered.contains("staging-token"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");

        let profile = config.profiles.get("staging").expect("staging profile");
        let rendered = format!("{profile:?}");
        assert!(!rendered.contains("staging-token"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");

        let overrides = Overrides {
            token: Some("cli-secret-token".to_string()),
            ..Overrides::default()
        };
        let rendered = format!("{overrides:?}");
        assert!(!rendered.contains("cli-secret-token"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");

        let resolved = ResolvedConfig {
            server_url: "https://example.invalid".to_string(),
            server_url_defaulted: false,
            token: Some("resolved-secret-token".to_string()),
            ca_cert: None,
        };
        let rendered = format!("{resolved:?}");
        assert!(!rendered.contains("resolved-secret-token"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }
}
