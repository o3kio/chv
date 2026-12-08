//! Build identity shared by the control plane and chvctl (#856).

use serde::{Deserialize, Serialize};

/// The HTTP API major path the binaries speak ("v1").
/// Bump only when a new major HTTP path ships (see
/// docs/specs/ops/bff-http-api-versioning.md); within a major, changes are
/// additive by policy, so equal schema == compatible.
pub const API_SCHEMA_VERSION: &str = "v1";

/// The build identity a binary reports to its peers.
///
/// Discovery only: this is not runtime negotiation. `api_schema` names the
/// major HTTP path the binary speaks; two builds with the same schema are
/// compatible by the additive-only policy for a major path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    pub version: String,
    pub commit: String,
    pub build_date: String,
    pub channel: String,
    pub api_schema: String,
}

impl BuildInfo {
    pub fn new(
        version: impl Into<String>,
        commit: impl Into<String>,
        build_date: impl Into<String>,
        channel: impl Into<String>,
    ) -> Self {
        Self {
            version: version.into(),
            commit: commit.into(),
            build_date: build_date.into(),
            channel: channel.into(),
            api_schema: API_SCHEMA_VERSION.into(),
        }
    }

    /// Fallback for embedders/tests that have no binary build metadata.
    pub fn unknown() -> Self {
        Self::new(env!("CARGO_PKG_VERSION"), "unknown", "unknown", "unknown")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_populates_the_api_schema() {
        let info = BuildInfo::new("1.2.3", "deadbeef", "2026-12-08", "rc");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.commit, "deadbeef");
        assert_eq!(info.build_date, "2026-12-08");
        assert_eq!(info.channel, "rc");
        assert_eq!(info.api_schema, API_SCHEMA_VERSION);
    }

    #[test]
    fn serde_round_trip() {
        let info = BuildInfo::new("1.2.3", "deadbeef", "2026-12-08", "rc");
        let json = serde_json::to_string(&info).expect("serialize build info");
        let decoded: BuildInfo = serde_json::from_str(&json).expect("deserialize build info");
        assert_eq!(decoded, info);
    }

    #[test]
    fn unknown_carries_the_current_api_schema() {
        let info = BuildInfo::unknown();
        assert_eq!(info.api_schema, API_SCHEMA_VERSION);
    }
}
