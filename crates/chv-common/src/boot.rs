//! Shared boot-mode vocabulary (ADR-022 contract §3).
//!
//! Kept in `chv-common` so lower layers such as the hypervisor API can name
//! the mode without depending on the Core domain crate. The Core domain
//! re-exports this exact type.

use serde::{Deserialize, Serialize};

/// Durable and JSON boot-mode value (contract §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootMode {
    Firmware,
    DirectKernel,
}

impl BootMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::DirectKernel => "direct_kernel",
        }
    }

    /// CLI spelling: `firmware` or `direct-kernel`.
    pub const fn cli_value(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::DirectKernel => "direct-kernel",
        }
    }
}

impl std::fmt::Display for BootMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
