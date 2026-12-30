//! Root-only staging directory helpers.
//!
//! Every helper-owned file is created with `O_CREAT|O_EXCL` (never follows a
//! symlink) and mode 0600; directories are mode 0700. Errors name paths and
//! roles only, never file contents.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const METADATA_FILE: &str = "metadata.json";
pub const CP_SERVER_CA_FILE: &str = "cp-server-ca.pem";
pub const CP_CLIENT_CA_FILE: &str = "cp-client-ca.pem";
pub const NODE_CA_FILE: &str = "node-ca.pem";
pub const BOOTSTRAP_CERT_FILE: &str = "bootstrap.crt";
pub const BOOTSTRAP_KEY_FILE: &str = "bootstrap.key";
pub const BOOTSTRAP_TOKEN_FILE: &str = "bootstrap.token";
pub const IDENTITY_DIR: &str = "identity";
pub const ENROLLMENT_MARKER_FILE: &str = ".enrollment-in-progress";
pub const CLIENT_CERT_FILE: &str = "client.crt";
pub const CLIENT_KEY_FILE: &str = "client.key";
pub const CA_CERT_FILE: &str = "ca.crt";
pub const SERVER_CERT_FILE: &str = "server.crt";
pub const SERVER_KEY_FILE: &str = "server.key";
pub const ENROLLMENT_METADATA_FILE: &str = "enrollment.json";
pub const NODE_CREDENTIAL_FILE: &str = "node-credential.json";
pub const NODE_ID_FILE: &str = "node_id";
pub const CONTROL_PLANE_URL_FILE: &str = "control_plane_url";
pub const ADVERTISE_ADDR_FILE: &str = "advertise_addr";
pub const AGENT_GRPC_PORT_FILE: &str = "agent_grpc_port";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StageMetadata {
    pub schema_version: u32,
    pub mode: String,
    pub node_id: String,
    pub control_plane_url: String,
    pub advertise_addr: String,
    pub ca_fingerprint_sha256: String,
    pub cp_client_ca_fingerprint_sha256: String,
    pub node_ca_fingerprint_sha256: String,
    /// Token mode: the staged identity generation name (under `identity/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_generation: Option<String>,
    /// Token mode staged a complete managed identity + enrollment marker.
    #[serde(default)]
    pub enrollment_staged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_grpc_port: Option<u16>,
}

pub fn prepare_out_dir(out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("cannot create staging directory {}: {e}", out_dir.display()))?;
    let metadata = fs::symlink_metadata(out_dir).map_err(|e| {
        format!(
            "cannot inspect staging directory {}: {e}",
            out_dir.display()
        )
    })?;
    if !metadata.file_type().is_dir() {
        return Err(format!(
            "staging path {} must be a real directory, not a symlink or special file",
            out_dir.display()
        ));
    }
    let mut entries = fs::read_dir(out_dir).map_err(|e| {
        format!(
            "cannot inspect staging directory {}: {e}",
            out_dir.display()
        )
    })?;
    if entries.next().is_some() {
        return Err(format!(
            "staging directory {} must be empty; chv-node-join refuses to overwrite existing files",
            out_dir.display()
        ));
    }
    fs::set_permissions(out_dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
        format!(
            "cannot set mode on staging directory {}: {e}",
            out_dir.display()
        )
    })
}

pub fn write_new_file(dir: &Path, name: &str, contents: &[u8]) -> Result<PathBuf, String> {
    let path = dir.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("cannot create staged file {}: {e}", path.display()))?;
    file.write_all(contents)
        .map_err(|e| format!("cannot write staged file {}: {e}", path.display()))?;
    file.sync_all()
        .map_err(|e| format!("cannot fsync staged file {}: {e}", path.display()))?;
    Ok(path)
}

pub fn write_new_file_relative_mode(
    root: &Path,
    relative: &str,
    contents: &[u8],
    mode: u32,
) -> Result<PathBuf, String> {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&path)
        .map_err(|e| format!("cannot create staged file {}: {e}", path.display()))?;
    file.write_all(contents)
        .map_err(|e| format!("cannot write staged file {}: {e}", path.display()))?;
    file.sync_all()
        .map_err(|e| format!("cannot fsync staged file {}: {e}", path.display()))?;
    Ok(path)
}

pub fn write_public_metadata(
    out_dir: &Path,
    node_id: &str,
    control_plane_url: &str,
    advertise_addr: &str,
    agent_grpc_port: u16,
    metadata: &StageMetadata,
) -> Result<(), String> {
    let metadata_bytes = serde_json::to_vec(metadata)
        .map_err(|e| format!("cannot serialize staging metadata: {e}"))?;
    write_new_file(out_dir, METADATA_FILE, &metadata_bytes)?;
    write_new_file(out_dir, NODE_ID_FILE, format!("{node_id}\n").as_bytes())?;
    write_new_file(
        out_dir,
        CONTROL_PLANE_URL_FILE,
        format!("{control_plane_url}\n").as_bytes(),
    )?;
    write_new_file(
        out_dir,
        ADVERTISE_ADDR_FILE,
        format!("{advertise_addr}\n").as_bytes(),
    )?;
    write_new_file(
        out_dir,
        AGENT_GRPC_PORT_FILE,
        format!("{agent_grpc_port}\n").as_bytes(),
    )?;
    Ok(())
}

pub fn create_private_dir(path: &Path) -> Result<(), String> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(path)
                .map_err(|e| format!("cannot inspect staging directory {}: {e}", path.display()))?;
            if !metadata.file_type().is_dir() {
                return Err(format!(
                    "staging path {} must be a real directory, not a symlink or special file",
                    path.display()
                ));
            }
        }
        Err(error) => {
            return Err(format!(
                "cannot create staging directory {}: {error}",
                path.display()
            ))
        }
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| {
        format!(
            "cannot set mode on staging directory {}: {e}",
            path.display()
        )
    })
}

pub fn cleanup_out_dir(out_dir: &Path) {
    // Only remove directories this helper populated; callers create a fresh
    // root-only staging directory, so recursive cleanup is bounded.
    let _ = fs::remove_dir_all(out_dir);
}
