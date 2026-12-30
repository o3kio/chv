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

/// A fresh, invocation-owned private staging directory next to `out_dir`.
///
/// `prepare` validates `out_dir` without modifying it (it must be absent or
/// an existing empty real directory) and allocates a uniquely named sibling
/// temporary directory on the same filesystem. Callers write every staged
/// file into [`StagingDir::path`] and only publish the complete directory to
/// `out_dir` with [`StagingDir::commit`], which atomically renames our fresh
/// temporary directory into place. Dropping an uncommitted plan removes only
/// the private temporary directory and any empty parent directories this
/// invocation created; it never recursively deletes the operator's
/// pre-existing `out_dir`.
#[derive(Debug)]
pub struct StagingDir {
    out_dir: PathBuf,
    temp_dir: PathBuf,
    created_parents: Vec<PathBuf>,
    finished: bool,
}

impl StagingDir {
    pub fn prepare(out_dir: &Path) -> Result<Self, String> {
        if out_dir.as_os_str().is_empty() {
            return Err("staging directory path must not be empty".into());
        }
        match fs::symlink_metadata(out_dir) {
            Ok(metadata) => {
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
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect staging directory {}: {error}",
                    out_dir.display()
                ))
            }
        }

        let parent = out_dir
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut created_parents = Vec::new();
        if let Err(error) = ensure_dir_tracked(parent, &mut created_parents) {
            cleanup_created_parents(&created_parents);
            return Err(error);
        }

        let temp_dir = parent.join(format!(
            ".chv-node-join-stage-{}",
            uuid::Uuid::new_v4().simple()
        ));
        if let Err(error) = fs::create_dir(&temp_dir) {
            cleanup_created_parents(&created_parents);
            return Err(format!(
                "cannot create staging directory next to {}: {error}",
                out_dir.display()
            ));
        }
        if let Err(error) = fs::set_permissions(&temp_dir, fs::Permissions::from_mode(0o700)) {
            let _ = fs::remove_dir(&temp_dir);
            cleanup_created_parents(&created_parents);
            return Err(format!(
                "cannot set mode on staging directory next to {}: {error}",
                out_dir.display()
            ));
        }

        Ok(Self {
            out_dir: out_dir.to_path_buf(),
            temp_dir,
            created_parents,
            finished: false,
        })
    }

    /// Path to the private temporary directory this invocation owns.
    pub fn path(&self) -> &Path {
        &self.temp_dir
    }

    /// Publish the completed staging directory at `out_dir`.
    ///
    /// An existing empty `out_dir` is removed with non-recursive `rmdir`
    /// immediately before the rename; if it became non-empty concurrently,
    /// this fails closed and leaves all operator files untouched.
    pub fn commit(mut self) -> Result<(), String> {
        match fs::symlink_metadata(&self.out_dir) {
            Ok(metadata) => {
                if !metadata.file_type().is_dir() {
                    let message = format!(
                        "staging path {} must be a real directory, not a symlink or special file",
                        self.out_dir.display()
                    );
                    self.finish_cleanup();
                    return Err(message);
                }
                match fs::read_dir(&self.out_dir) {
                    Ok(mut entries) => {
                        if entries.next().is_some() {
                            let message = format!(
                                "staging directory {} became non-empty before commit; chv-node-join refuses to overwrite existing files",
                                self.out_dir.display()
                            );
                            self.finish_cleanup();
                            return Err(message);
                        }
                    }
                    Err(error) => {
                        let message = format!(
                            "cannot inspect staging directory {}: {error}",
                            self.out_dir.display()
                        );
                        self.finish_cleanup();
                        return Err(message);
                    }
                }
                if let Err(error) = fs::remove_dir(&self.out_dir) {
                    let message = format!(
                        "cannot replace empty staging directory {}: {error}",
                        self.out_dir.display()
                    );
                    self.finish_cleanup();
                    return Err(message);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                let message = format!(
                    "cannot inspect staging directory {}: {error}",
                    self.out_dir.display()
                );
                self.finish_cleanup();
                return Err(message);
            }
        }

        if let Err(error) = fs::rename(&self.temp_dir, &self.out_dir) {
            let message = format!(
                "cannot move staged files into {}: {error}",
                self.out_dir.display()
            );
            self.finish_cleanup();
            return Err(message);
        }
        self.finished = true;
        Ok(())
    }

    fn finish_cleanup(&mut self) {
        if self.finished {
            return;
        }
        if let Ok(metadata) = fs::symlink_metadata(&self.temp_dir) {
            if metadata.file_type().is_dir() {
                let _ = fs::remove_dir_all(&self.temp_dir);
            }
        }
        cleanup_created_parents(&self.created_parents);
        self.finished = true;
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        self.finish_cleanup();
    }
}

fn ensure_dir_tracked(dir: &Path, created: &mut Vec<PathBuf>) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    match fs::symlink_metadata(dir) {
        Ok(metadata) => {
            if metadata.file_type().is_dir() {
                return Ok(());
            }
            return Err(format!(
                "staging parent {} must be a real directory, not a symlink or special file",
                dir.display()
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot inspect staging parent {}: {error}",
                dir.display()
            ))
        }
    }
    let parent = dir
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent != dir {
        ensure_dir_tracked(parent, created)?;
    }
    match fs::create_dir(dir) {
        Ok(()) => {
            created.push(dir.to_path_buf());
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|error| {
                format!(
                    "cannot set mode on staging parent {}: {error}",
                    dir.display()
                )
            })
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(dir).map_err(|error| {
                format!("cannot inspect staging parent {}: {error}", dir.display())
            })?;
            if !metadata.file_type().is_dir() {
                return Err(format!(
                    "staging parent {} must be a real directory, not a symlink or special file",
                    dir.display()
                ));
            }
            Ok(())
        }
        Err(error) => Err(format!(
            "cannot create staging parent {}: {error}",
            dir.display()
        )),
    }
}

fn cleanup_created_parents(created: &[PathBuf]) {
    for dir in created.iter().rev() {
        let _ = fs::remove_dir(dir);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_refuses_non_empty_out_dir_without_touching_it() {
        let root = tempfile::tempdir().unwrap();
        let out_dir = root.path().join("operator-owned");
        fs::create_dir(&out_dir).unwrap();
        fs::write(out_dir.join("keep.txt"), b"important").unwrap();

        let error = StagingDir::prepare(&out_dir).expect_err("non-empty out dir must be refused");
        assert!(error.contains("must be empty"), "unexpected error: {error}");
        assert_eq!(fs::read(out_dir.join("keep.txt")).unwrap(), b"important");
        assert!(fs::read_dir(&out_dir).unwrap().count() == 1);
    }

    #[test]
    fn abort_leaves_existing_empty_out_dir_and_parent_untouched() {
        let root = tempfile::tempdir().unwrap();
        let out_dir = root.path().join("existing-empty");
        fs::create_dir(&out_dir).unwrap();
        fs::write(root.path().join("sibling.txt"), b"keep").unwrap();

        {
            let staging = StagingDir::prepare(&out_dir).unwrap();
            assert!(staging.path().is_dir());
            write_new_file(staging.path(), "staged.txt", b"secret").unwrap();
        }

        assert!(out_dir.is_dir());
        assert!(fs::read_dir(&out_dir).unwrap().next().is_none());
        assert_eq!(fs::read(root.path().join("sibling.txt")).unwrap(), b"keep");
        let leftovers: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".chv-node-join-stage-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary staging dir leaked");
    }

    #[test]
    fn commit_replaces_empty_out_dir_and_cleans_created_parent_dirs_on_abort() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("created-parent").join("out");
        {
            let staging = StagingDir::prepare(&nested).unwrap();
            write_new_file(staging.path(), "marker", b"ok").unwrap();
        }
        assert!(!nested.exists());
        assert!(!root.path().join("created-parent").exists());

        let out_dir = root.path().join("existing-empty");
        fs::create_dir(&out_dir).unwrap();
        let staging = StagingDir::prepare(&out_dir).unwrap();
        write_new_file(staging.path(), "marker", b"ok").unwrap();
        staging.commit().unwrap();
        assert_eq!(fs::read(out_dir.join("marker")).unwrap(), b"ok");
        assert!(fs::symlink_metadata(&out_dir).unwrap().file_type().is_dir());
    }

    #[test]
    fn commit_refuses_to_delete_files_created_in_out_dir_after_prepare() {
        let root = tempfile::tempdir().unwrap();
        let out_dir = root.path().join("existing-empty");
        fs::create_dir(&out_dir).unwrap();
        let staging = StagingDir::prepare(&out_dir).unwrap();
        write_new_file(staging.path(), "staged.txt", b"secret").unwrap();
        fs::write(out_dir.join("appeared-later.txt"), b"operator-data").unwrap();

        let error = staging.commit().expect_err("commit must fail closed");
        assert!(
            error.contains("became non-empty"),
            "unexpected error: {error}"
        );
        assert_eq!(
            fs::read(out_dir.join("appeared-later.txt")).unwrap(),
            b"operator-data"
        );
        assert_eq!(fs::read_dir(&out_dir).unwrap().count(), 1);
        let leftovers: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".chv-node-join-stage-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary staging dir leaked");
    }
}
