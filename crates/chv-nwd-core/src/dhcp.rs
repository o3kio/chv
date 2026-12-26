use chv_errors::ChvError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex, Weak};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::info;

/// Monotonic suffix for atomic-rewrite temp files, so two concurrent
/// detaches of different VMs on the same network never collide on a name
/// generated within the same millisecond.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const RUNTIME_DIR: &str = "/run/chv/nwd";

/// Per-network in-process serialization for ALL DHCP hosts-file mutations
/// (attach/replace, detach, scope ensure/update, and network teardown/delete).
/// Keyed by the lock file path (state dir + network id) so independent state
/// directories in tests do not contend with each other.
type NetworkMutex = tokio::sync::Mutex<()>;
static DHCP_NETWORK_LOCKS: LazyLock<StdMutex<HashMap<PathBuf, Weak<NetworkMutex>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn network_mutex_for(lock_path: &Path) -> Arc<NetworkMutex> {
    let mut map = DHCP_NETWORK_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = map.get(lock_path).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(NetworkMutex::new(()));
    map.insert(lock_path.to_path_buf(), Arc::downgrade(&created));
    created
}

/// Guard combining the in-process per-network async mutex with an OS advisory
/// file lock on `<state_dir>/.dnsmasq-<network_id>.lock`. The OS lock ensures
/// two nwd processes pointing at the same state directory cannot interleave a
/// read-modify-write on the same hosts file.
pub(crate) struct NetworkDhcpGuard {
    _in_process: tokio::sync::OwnedMutexGuard<()>,
    #[cfg(unix)]
    file: Option<std::fs::File>,
}

impl Drop for NetworkDhcpGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(file) = self.file.take() {
            use std::os::fd::AsRawFd;
            // Closing the descriptor also releases the lock; explicit unlock
            // keeps the intent clear and is non-blocking.
            // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by
            // this guard and `LOCK_UN` is a valid flock operation.
            let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
            drop(file);
        }
    }
}

#[cfg(unix)]
fn acquire_file_lock(path: &Path) -> Result<std::fs::File, ChvError> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| ChvError::Io {
            path: path.to_string_lossy().to_string(),
            source: e,
        })?;
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by this
    // function for the duration of the call and `LOCK_EX` is a valid flock
    // operation.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(ChvError::Io {
            path: path.to_string_lossy().to_string(),
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(file)
}

async fn acquire_network_guard(
    state_dir: &Path,
    network_id: &str,
) -> Result<NetworkDhcpGuard, ChvError> {
    validate_network_id(network_id)?;
    let lock_path = state_dir.join(format!(".dnsmasq-{network_id}.lock"));
    let mutex = network_mutex_for(&lock_path);
    let in_process = mutex.lock_owned().await;
    #[cfg(unix)]
    let file = if state_dir.is_dir() {
        let path = lock_path;
        Some(
            tokio::task::spawn_blocking(move || acquire_file_lock(&path))
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("DHCP lock task failed: {e}"),
                })??,
        )
    } else {
        None
    };
    Ok(NetworkDhcpGuard {
        _in_process: in_process,
        #[cfg(unix)]
        file,
    })
}

/// Canonical safe-id validation shared with Core/agent/control-plane and the
/// rest of nwd (`chv_common::validate_safe_id`): non-empty, <=128 ASCII
/// bytes, `[A-Za-z0-9._-]`, never `.` or a `..` substring.
pub(crate) fn validate_network_id(network_id: &str) -> Result<(), ChvError> {
    chv_common::validate_safe_id(network_id).map_err(|reason| ChvError::InvalidArgument {
        field: "network_id".to_string(),
        reason: format!("network_id {network_id:?} {reason}"),
    })
}

/// Validate the host-reservation fields before they are interpolated into a
/// comma/newline-delimited dnsmasq hosts file. Empty MAC/IP keep their legacy
/// no-op meaning and are handled by callers before this check.
fn validate_host_reservation_fields(
    mac: &str,
    ip: &str,
    replace_mac: &str,
) -> Result<(), ChvError> {
    if mac.contains([',', '\n', '\r']) {
        return Err(ChvError::InvalidArgument {
            field: "mac_address".to_string(),
            reason: "MAC address contains a delimiter or newline".to_string(),
        });
    }
    if ip.contains([',', '\n', '\r']) {
        return Err(ChvError::InvalidArgument {
            field: "ip_address".to_string(),
            reason: "IP address contains a delimiter or newline".to_string(),
        });
    }
    if !replace_mac.is_empty() && replace_mac.contains([',', '\n', '\r']) {
        return Err(ChvError::InvalidArgument {
            field: "replace_mac_address".to_string(),
            reason: "replace MAC contains a delimiter or newline".to_string(),
        });
    }
    Ok(())
}

/// Persistent DHCP state (rc.8 blocker B9 follow-up). `RuntimeDirectory=` is
/// wiped on every nwd stop/restart, so a MAC→IP reservation kept under
/// `/run/chv/nwd` died with the process: the restarted dnsmasq no longer
/// reserved the Core-assigned address, and a DHCP guest could renew onto a
/// different address with no matching firewall policy. Reservations are
/// desired-state derived from the VM NIC attachments, so they belong beside
/// the topology journal in the daemon's persistent state directory. Lease
/// files stay in `/run` (B4): a restarted client re-acquires, but the
/// authoritative address stays reserved.
pub(crate) const STATE_DIR: &str = "/var/lib/chv/nwd/dhcp";

/// Persistent DHCP state directory + runtime dnsmasq files, with serialized
/// transactional access to one network's hosts file. Production uses
/// [`DhcpStore::default`] (`/var/lib/chv/nwd/dhcp`, `/run/chv/nwd`); tests can
/// point an instance at a tempdir and share the same store between the nwd
/// handler and executor.
#[derive(Clone, Debug)]
pub struct DhcpStore {
    state_dir: PathBuf,
    runtime_dir: PathBuf,
    /// One-shot fault-injection hook for hosts-write failure tests. Always
    /// present (cheap) so integration tests can exercise rollback without
    /// requiring root-only filesystem tricks.
    fail_next_write: Arc<AtomicBool>,
    /// Test-only: fail the Nth upcoming checked write (`N=1` is the next).
    fail_write_on_call: Arc<AtomicUsize>,
    /// Test-only: make the next dnsmasq start return NetworkUnavailable so
    /// scope rollback tests are deterministic without a real dnsmasq.
    fail_next_dnsmasq_start: Arc<AtomicBool>,
    /// Test-only: hold the per-network scope guard after reading the existing
    /// config so a concurrent scope test can prove serialization.
    scope_write_delay_ms: Arc<AtomicU64>,
    /// Test-only: fail the Nth upcoming rollback restore (`N=1` is the next)
    /// so combined original + rollback error reporting is deterministic.
    fail_rollback_write_on_call: Arc<AtomicUsize>,
}

/// Undo record for one attach/replace DHCP hosts-file transaction. Enough to
/// restore the previous reservation(s) under the per-network lock even if
/// unrelated reservations changed concurrently in the meantime.
#[derive(Clone, Debug)]
pub struct DhcpAttachUndo {
    network_id: String,
    main_mac: String,
    replace_mac: String,
    original: Option<String>,
    applied: Option<String>,
    mutated: bool,
}

impl DhcpAttachUndo {
    fn noop(network_id: &str, main_mac: &str, replace_mac: &str) -> Self {
        Self {
            network_id: network_id.to_string(),
            main_mac: main_mac.to_string(),
            replace_mac: replace_mac.to_string(),
            original: None,
            applied: None,
            mutated: false,
        }
    }

    pub fn is_mutated(&self) -> bool {
        self.mutated
    }
}

impl Default for DhcpStore {
    fn default() -> Self {
        Self::new(STATE_DIR, RUNTIME_DIR)
    }
}

impl DhcpStore {
    pub fn new(state_dir: impl Into<PathBuf>, runtime_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            runtime_dir: runtime_dir.into(),
            fail_next_write: Arc::new(AtomicBool::new(false)),
            fail_write_on_call: Arc::new(AtomicUsize::new(0)),
            fail_next_dnsmasq_start: Arc::new(AtomicBool::new(false)),
            scope_write_delay_ms: Arc::new(AtomicU64::new(0)),
            fail_rollback_write_on_call: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub(crate) fn conf_path(&self, network_id: &str) -> PathBuf {
        self.runtime_dir
            .join(format!("dnsmasq-{}.conf", network_id))
    }

    pub(crate) fn pid_path(&self, network_id: &str) -> PathBuf {
        self.runtime_dir.join(format!("dnsmasq-{}.pid", network_id))
    }

    pub(crate) fn lease_path(&self, network_id: &str) -> PathBuf {
        self.runtime_dir
            .join(format!("dnsmasq-{}.leases", network_id))
    }

    /// Persistent `dhcp-hostsfile` for one network. Shared by the topology
    /// executor's `start_dnsmasq` path and the `EnsureDhcpScope` path so both
    /// daemons (there is only one dnsmasq per network) read the same reservations.
    pub fn hosts_path(&self, network_id: &str) -> PathBuf {
        self.state_dir.join(format!("dnsmasq-{}.hosts", network_id))
    }

    /// Create the persistent reservation directory with the same `0700` contract
    /// the systemd unit enforces. The unit's `ExecStartPre=` normally creates it,
    /// but a supervisor/non-systemd start (or a directory removed at runtime) can
    /// reach the daemon-created path, and MAC→IP mappings must not be
    /// world-readable in that case.
    pub async fn ensure_state_dir(&self) -> Result<(), ChvError> {
        tokio::fs::create_dir_all(&self.state_dir)
            .await
            .map_err(|e| ChvError::Io {
                path: self.state_dir.to_string_lossy().to_string(),
                source: e,
            })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                tokio::fs::set_permissions(&self.state_dir, std::fs::Permissions::from_mode(0o700))
                    .await;
        }
        Ok(())
    }

    /// Test-only fault injection: the next DHCP-managed file write (hosts or
    /// dnsmasq config) fails with a synthetic I/O error before any bytes are
    /// replaced.
    #[doc(hidden)]
    pub fn fail_next_hosts_write(&self) {
        self.fail_next_write.store(true, Ordering::SeqCst);
    }

    /// Test-only persistent write-failure toggle.
    #[doc(hidden)]
    pub fn set_hosts_write_failure(&self, enabled: bool) {
        self.fail_next_write.store(enabled, Ordering::SeqCst);
    }

    /// Test-only: fail the Nth upcoming checked scope/hosts write (1-based).
    #[doc(hidden)]
    pub fn fail_hosts_write_on_call(&self, call: usize) {
        self.fail_write_on_call.store(call, Ordering::SeqCst);
    }

    /// Test-only: fail the next dnsmasq spawn so start-failure rollback is
    /// deterministic in tests.
    #[doc(hidden)]
    pub fn fail_next_dnsmasq_start(&self) {
        self.fail_next_dnsmasq_start.store(true, Ordering::SeqCst);
    }

    /// Test-only: hold the scope guard for `delay_ms` after reading existing
    /// config, making concurrent DHCP/DNS scope interleavings deterministic.
    #[doc(hidden)]
    pub fn set_scope_write_delay_ms(&self, delay_ms: u64) {
        self.scope_write_delay_ms.store(delay_ms, Ordering::SeqCst);
    }

    /// Test-only: fail the Nth upcoming scope rollback restore (1-based).
    #[doc(hidden)]
    pub fn fail_rollback_write_on_call(&self, call: usize) {
        self.fail_rollback_write_on_call
            .store(call, Ordering::SeqCst);
    }

    pub(crate) async fn acquire_guard(
        &self,
        network_id: &str,
    ) -> Result<NetworkDhcpGuard, ChvError> {
        acquire_network_guard(&self.state_dir, network_id).await
    }

    async fn write_bytes_checked(&self, path: &Path, content: &[u8]) -> Result<(), ChvError> {
        if self.fail_next_write.swap(false, Ordering::SeqCst) {
            return Err(ChvError::Io {
                path: path.to_string_lossy().to_string(),
                source: std::io::Error::other("injected DHCP file write failure"),
            });
        }
        let scheduled =
            self.fail_write_on_call
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                });
        if scheduled == Ok(1) {
            return Err(ChvError::Io {
                path: path.to_string_lossy().to_string(),
                source: std::io::Error::other("injected DHCP file write failure"),
            });
        }
        write_file_bytes_atomically(path, content).await
    }

    async fn write_hosts_checked(&self, path: &Path, content: &str) -> Result<(), ChvError> {
        self.write_bytes_checked(path, content.as_bytes()).await
    }

    pub(crate) async fn snapshot_and_write_scope_file_checked(
        &self,
        path: &Path,
        content: &[u8],
        written: &mut Vec<ScopeWrittenFile>,
    ) -> Result<(), ChvError> {
        let prior = read_optional_bytes(path).await?;
        self.write_bytes_checked(path, content).await?;
        written.push(ScopeWrittenFile {
            path: path.to_path_buf(),
            prior,
        });
        Ok(())
    }

    pub(crate) async fn scope_write_delay(&self) {
        let delay = self.scope_write_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
    }

    /// Start dnsmasq with the given config under the shared per-network guard,
    /// writing hosts/config atomically and rolling both back to their exact
    /// prior bytes (removing newly-created files) if the spawn fails.
    pub(crate) async fn start_dnsmasq_with_config(
        &self,
        network_id: &str,
        config: &str,
    ) -> Result<(), ChvError> {
        validate_network_id(network_id)?;
        tokio::fs::create_dir_all(&self.runtime_dir)
            .await
            .map_err(|e| ChvError::Io {
                path: self.runtime_dir.to_string_lossy().to_string(),
                source: e,
            })?;
        self.ensure_state_dir().await?;
        let _guard = self.acquire_guard(network_id).await?;
        if is_dnsmasq_running_at(&self.runtime_dir, network_id).await {
            return Ok(());
        }
        let mut written = Vec::new();
        let hosts = self.hosts_path(network_id);
        if read_optional_bytes(&hosts).await?.is_none() {
            if let Err(error) = self
                .snapshot_and_write_scope_file_checked(&hosts, b"", &mut written)
                .await
            {
                return Err(self.rollback_scope_failure(&written, error).await);
            }
        }
        let conf = self.conf_path(network_id);
        if let Err(error) = self
            .snapshot_and_write_scope_file_checked(&conf, config.as_bytes(), &mut written)
            .await
        {
            return Err(self.rollback_scope_failure(&written, error).await);
        }
        if let Err(error) = self.spawn_dnsmasq(network_id).await {
            return Err(self.rollback_scope_failure(&written, error).await);
        }
        Ok(())
    }

    pub(crate) async fn spawn_dnsmasq(&self, network_id: &str) -> Result<(), ChvError> {
        if self.fail_next_dnsmasq_start.swap(false, Ordering::SeqCst) {
            return Err(ChvError::NetworkUnavailable {
                resource: "dnsmasq".to_string(),
                reason: "injected dnsmasq start failure".to_string(),
            });
        }
        let conf = self.conf_path(network_id);
        let pid = self.pid_path(network_id);
        let lease = self.lease_path(network_id);
        let out = Command::new("dnsmasq")
            .args([
                &format!("--conf-file={}", conf.display()),
                &format!("--pid-file={}", pid.display()),
                &format!("--dhcp-leasefile={}", lease.display()),
            ])
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "dnsmasq".to_string(),
                source: e,
            })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(ChvError::NetworkUnavailable {
                resource: "dnsmasq".to_string(),
                reason: format!("dnsmasq start failed: {}", stderr),
            });
        }
        Ok(())
    }

    async fn remove_hosts_file_checked(&self, path: &Path) -> Result<bool, ChvError> {
        match tokio::fs::remove_file(path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => {
                return Err(ChvError::Io {
                    path: path.to_string_lossy().to_string(),
                    source: e,
                })
            }
        }
        if let Some(parent) = path.parent() {
            sync_dir(parent).await?;
        }
        Ok(true)
    }

    /// Ensure the network's hosts file exists (empty when absent) without
    /// ever truncating existing reservations. Serialized with every other
    /// hosts-file mutation for the network.
    pub async fn ensure_hosts_file(&self, network_id: &str) -> Result<(), ChvError> {
        validate_network_id(network_id)?;
        self.ensure_state_dir().await?;
        let _guard = self.acquire_guard(network_id).await?;
        let path = self.hosts_path(network_id);
        if read_hosts_file(&path).await?.is_none() {
            self.write_hosts_checked(&path, "").await?;
        }
        Ok(())
    }

    /// Remove a network's persisted reservations. Called only by topology
    /// teardown: an MTU re-assert restarts dnsmasq and must keep the file.
    /// Fails closed on a real I/O error (the caller treats it as a failed
    /// delete), because a surviving reservation would be inherited by a network
    /// re-created under the same id.
    pub async fn remove_hosts(&self, network_id: &str) -> Result<(), ChvError> {
        validate_network_id(network_id)?;
        // Removal is idempotent and must not create the state directory: a
        // missing directory means no persisted reservations exist, and
        // teardown must still converge on hosts where the daemon cannot
        // create that path.
        let _guard = self.acquire_guard(network_id).await?;
        let path = self.hosts_path(network_id);
        // Mirror the topology journal: an unlink that is not durable could
        // reappear after a host crash, and a network re-created under the same id
        // would inherit the old MAC→IP map.
        let _ = self.remove_hosts_file_checked(&path).await?;
        Ok(())
    }

    /// Remove ONE VM NIC's MAC→IP reservation from a network's dnsmasq hosts file
    /// (#792). This is the per-attachment sibling of [`Self::remove_hosts`], which
    /// owns whole-network teardown and must keep its semantics.
    ///
    /// Behavior:
    /// - an empty `mac` is a no-op for legacy callers (they predate `vm_mac` on
    ///   `DetachVmNicRequest`);
    /// - a missing hosts file, or a file with no matching MAC, is a successful
    ///   no-op (duplicate detach / retried delete);
    /// - only lines whose first comma-separated field equals `mac`
    ///   (case-insensitive) are removed; every other reservation is preserved
    ///   byte-for-byte;
    /// - the rewrite is atomic (temp file in the state directory, fsync, rename,
    ///   directory fsync) so a crash cannot truncate the remaining reservations;
    /// - a running dnsmasq is reloaded with `SIGHUP` after the rewrite.
    ///
    /// Returns `true` when a line was removed. Real I/O errors fail closed so the
    /// delete that owns the detach can retry rather than silently leaking the
    /// reservation.
    pub async fn remove_dhcp_host(&self, network_id: &str, mac: &str) -> Result<bool, ChvError> {
        validate_network_id(network_id)?;
        validate_host_reservation_fields(mac, "", "")?;
        let mac = mac.trim();
        if mac.is_empty() {
            return Ok(false);
        }
        // Do not create the state directory just to remove a reservation:
        // absent state means there is nothing to clear, and detach must remain
        // idempotent even when the directory cannot be created.
        let _guard = self.acquire_guard(network_id).await?;
        let path = self.hosts_path(network_id);
        let Some(content) = read_hosts_file(&path).await? else {
            return Ok(false);
        };
        let Some(rewritten) = remove_host_line(&content, mac) else {
            return Ok(false);
        };
        self.write_hosts_checked(&path, &rewritten).await?;
        reload_dnsmasq_at(&self.runtime_dir, network_id).await;
        Ok(true)
    }

    /// Combined attach/replace DHCP transaction. Serializes the read-modify-
    /// write + reload with every other hosts-file mutation for this network,
    /// snapshots the prior file for rollback, and never persists malformed
    /// reservations. Empty MAC/IP remain a documented no-op; delimiter/newline
    /// injection returns a typed invalid-argument error.
    pub async fn attach_host(
        &self,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
    ) -> Result<DhcpAttachUndo, ChvError> {
        validate_network_id(network_id)?;
        validate_host_reservation_fields(mac_address, ip_address, replace_mac_address)?;
        let mac = mac_address.trim();
        let ip = ip_address.trim();
        let replace_mac = replace_mac_address.trim();
        if mac.is_empty() || ip.is_empty() {
            return Ok(DhcpAttachUndo::noop(network_id, mac, replace_mac));
        }
        self.ensure_state_dir().await?;
        let _guard = self.acquire_guard(network_id).await?;
        let path = self.hosts_path(network_id);
        let original = read_hosts_file(&path).await?;
        let mut content = original.clone().unwrap_or_default();
        if !replace_mac.is_empty() && !replace_mac.eq_ignore_ascii_case(mac) {
            if let Some(rewritten) = remove_host_line(&content, replace_mac) {
                content = rewritten;
            }
        }
        if let Some(rewritten) = upsert_host_line(&content, mac, ip) {
            content = rewritten;
        }
        if original.as_deref() == Some(content.as_str()) {
            return Ok(DhcpAttachUndo {
                network_id: network_id.to_string(),
                main_mac: mac.to_string(),
                replace_mac: replace_mac.to_string(),
                applied: Some(content),
                original,
                mutated: false,
            });
        }
        self.write_hosts_checked(&path, &content).await?;
        reload_dnsmasq_at(&self.runtime_dir, network_id).await;
        Ok(DhcpAttachUndo {
            network_id: network_id.to_string(),
            main_mac: mac.to_string(),
            replace_mac: replace_mac.to_string(),
            original,
            applied: Some(content),
            mutated: true,
        })
    }

    /// Compensate a previously successful [`Self::attach_host`] after a later
    /// step (eBPF load, policy refresh, or durable config persistence) failed.
    /// If the hosts file still equals what attach wrote, restore the exact
    /// original bytes (or remove a newly created file); if an unrelated
    /// mutation landed in between, revert only the affected MAC reservations
    /// and preserve the unrelated changes.
    pub async fn revert_attach_host(&self, undo: &DhcpAttachUndo) -> Result<(), ChvError> {
        if !undo.mutated {
            return Ok(());
        }
        validate_network_id(&undo.network_id)?;
        self.ensure_state_dir().await?;
        let _guard = self.acquire_guard(&undo.network_id).await?;
        let path = self.hosts_path(&undo.network_id);
        let current = read_hosts_file(&path).await?;
        if current == undo.applied {
            match &undo.original {
                Some(content) => self.write_hosts_checked(&path, content).await?,
                None => {
                    let _ = self.remove_hosts_file_checked(&path).await?;
                }
            }
        } else {
            let mut affected = vec![undo.main_mac.as_str()];
            if !undo.replace_mac.is_empty()
                && !undo.replace_mac.eq_ignore_ascii_case(&undo.main_mac)
            {
                affected.push(undo.replace_mac.as_str());
            }
            let matches_affected = |line: &str| {
                let entry_mac = line.split(',').next().unwrap_or_default().trim();
                affected
                    .iter()
                    .any(|mac| !mac.is_empty() && entry_mac.eq_ignore_ascii_case(mac))
            };
            let current_content = current.clone().unwrap_or_default();
            let mut rewritten = String::new();
            for line_with_ending in current_content.split_inclusive('\n') {
                let line = line_with_ending.trim_end_matches(['\n', '\r']);
                if matches_affected(line) {
                    continue;
                }
                rewritten.push_str(line_with_ending);
            }
            if let Some(original) = &undo.original {
                for line_with_ending in original.split_inclusive('\n') {
                    let line = line_with_ending.trim_end_matches(['\n', '\r']);
                    if matches_affected(line) {
                        rewritten.push_str(line_with_ending);
                        if !line_with_ending.ends_with('\n') {
                            rewritten.push('\n');
                        }
                    }
                }
            }
            if rewritten.is_empty() {
                let _ = self.remove_hosts_file_checked(&path).await?;
            } else if current.as_deref() != Some(rewritten.as_str()) {
                self.write_hosts_checked(&path, &rewritten).await?;
            } else {
                return Ok(());
            }
        }
        reload_dnsmasq_at(&self.runtime_dir, &undo.network_id).await;
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct ScopeWrittenFile {
    pub(crate) path: PathBuf,
    pub(crate) prior: Option<Vec<u8>>,
}

pub(crate) async fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, ChvError> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ChvError::Io {
            path: path.to_string_lossy().to_string(),
            source: e,
        }),
    }
}

fn fail_scheduled_rollback(counter: Option<&AtomicUsize>) -> bool {
    let Some(counter) = counter else {
        return false;
    };
    counter.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
        remaining.checked_sub(1)
    }) == Ok(1)
}

async fn rollback_scope_writes(
    written: &[ScopeWrittenFile],
    fail_counter: Option<&AtomicUsize>,
) -> Option<String> {
    let mut failures = Vec::new();
    for file in written.iter().rev() {
        if fail_scheduled_rollback(fail_counter) {
            failures.push(format!(
                "restore {} failed: injected rollback write failure",
                file.path.display()
            ));
            continue;
        }
        let result = match &file.prior {
            Some(bytes) => write_file_bytes_atomically(&file.path, bytes).await,
            None => remove_file_durable(&file.path).await,
        };
        if let Err(error) = result {
            failures.push(format!("restore {} failed: {error}", file.path.display()));
        }
    }
    (!failures.is_empty()).then(|| failures.join("; "))
}

impl DhcpStore {
    pub(crate) async fn rollback_scope_failure(
        &self,
        written: &[ScopeWrittenFile],
        original: ChvError,
    ) -> ChvError {
        match rollback_scope_writes(written, Some(&self.fail_rollback_write_on_call)).await {
            Some(rollback) => scope_failure_with_rollback(original, &rollback),
            None => original,
        }
    }
}

/// Preserve the original typed error code while surfacing a compensation
/// failure, mirroring the attach rollback contract.
pub(crate) fn scope_failure_with_rollback(original: ChvError, rollback: &str) -> ChvError {
    let suffix = format!("; rollback also failed: {rollback}");
    match original {
        ChvError::BadRequest { reason } => ChvError::BadRequest {
            reason: format!("{reason}{suffix}"),
        },
        ChvError::InvalidArgument { field, reason } => ChvError::InvalidArgument {
            field,
            reason: format!("{reason}{suffix}"),
        },
        ChvError::Conflict { resource, id } => ChvError::Conflict {
            resource,
            id: format!("{id}{suffix}"),
        },
        ChvError::Precondition { code, reason } => ChvError::Precondition {
            code,
            reason: format!("{reason}{suffix}"),
        },
        ChvError::NotFound { resource, id } => ChvError::NotFound {
            resource,
            id: format!("{id}{suffix}"),
        },
        ChvError::NetworkUnavailable { resource, reason } => ChvError::NetworkUnavailable {
            resource,
            reason: format!("{reason}{suffix}"),
        },
        ChvError::Internal { reason } => ChvError::Internal {
            reason: format!("{reason}{suffix}"),
        },
        ChvError::Io { path, source } => ChvError::Io {
            path,
            source: std::io::Error::other(format!("{source}{suffix}")),
        },
        other => ChvError::Internal {
            reason: format!("{other}{suffix}"),
        },
    }
}

async fn read_hosts_file(path: &Path) -> Result<Option<String>, ChvError> {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Ok(Some(content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ChvError::Io {
            path: path.to_string_lossy().to_string(),
            source: e,
        }),
    }
}

/// Compatibility wrapper for the default state directory.
#[cfg(test)]
pub(crate) fn hosts_path(network_id: &str) -> PathBuf {
    DhcpStore::default().hosts_path(network_id)
}

/// Compatibility wrapper for the default state directory.
#[cfg(test)]
pub(crate) async fn remove_dhcp_host(network_id: &str, mac: &str) -> Result<bool, ChvError> {
    DhcpStore::default().remove_dhcp_host(network_id, mac).await
}

/// Path-injectable core of [`DhcpStore::remove_dhcp_host`]. Split out so the file
/// rewrite contract (matching, idempotency, atomic replace) is testable
/// against a tempdir instead of the daemon's real state directory.
#[cfg(test)]
async fn remove_dhcp_host_core(
    path: &Path,
    runtime_dir: &Path,
    network_id: &str,
    mac: &str,
) -> Result<bool, ChvError> {
    validate_host_reservation_fields(mac, "", "")?;
    let mac = mac.trim();
    if mac.is_empty() {
        return Ok(false);
    }
    let Some(content) = read_hosts_file(path).await? else {
        return Ok(false);
    };

    let Some(rewritten) = remove_host_line(&content, mac) else {
        return Ok(false);
    };

    write_file_atomically(path, &rewritten).await?;
    reload_dnsmasq_at(runtime_dir, network_id).await;
    Ok(true)
}

#[cfg(test)]
async fn remove_dhcp_host_at(path: &Path, network_id: &str, mac: &str) -> Result<bool, ChvError> {
    remove_dhcp_host_core(path, Path::new(RUNTIME_DIR), network_id, mac).await
}

/// Pure line upsert for a DHCP host reservation: replace any existing
/// reservation for `mac` (including updating its IP), drop duplicates, and
/// append a new line when the MAC is absent. Returns `None` when the map is
/// already exact or when the input is empty/malformed (never emits a
/// malformed `",", "mac,"` or newline-injected reservation). Kept pure so the
/// update/idempotency contract is unit testable without touching the real
/// state directory.
pub(crate) fn upsert_host_line(content: &str, mac: &str, ip: &str) -> Option<String> {
    let mac = mac.trim();
    let ip = ip.trim();
    if mac.is_empty()
        || ip.is_empty()
        || mac.contains([',', '\n', '\r'])
        || ip.contains([',', '\n', '\r'])
    {
        return None;
    }
    let desired = format!("{mac},{ip}");
    let mut rewritten = String::with_capacity(content.len() + desired.len() + 1);
    let mut found = false;
    let mut changed = false;
    for line_with_ending in content.split_inclusive('\n') {
        let line = line_with_ending.trim_end_matches(['\n', '\r']);
        let entry_mac = line.split(',').next().unwrap_or_default().trim();
        if entry_mac.eq_ignore_ascii_case(mac) {
            if !found {
                found = true;
                if line == desired {
                    rewritten.push_str(line_with_ending);
                } else {
                    changed = true;
                    rewritten.push_str(&desired);
                    rewritten.push('\n');
                }
            } else {
                changed = true;
            }
            continue;
        }
        rewritten.push_str(line_with_ending);
    }
    if !found {
        rewritten.push_str(&desired);
        rewritten.push('\n');
        return Some(rewritten);
    }
    changed.then_some(rewritten)
}

/// Path-injectable upsert used by unit tests. Empty MAC/IP inputs are a
/// documented no-op (`Ok(false)`); delimiter/newline injection is a typed
/// invalid-argument error so no malformed reservation is ever persisted.
#[cfg(test)]
pub(crate) async fn upsert_dhcp_host_at(
    path: &Path,
    network_id: &str,
    mac: &str,
    ip: &str,
) -> Result<bool, ChvError> {
    validate_host_reservation_fields(mac, ip, "")?;
    let mac = mac.trim();
    let ip = ip.trim();
    if mac.is_empty() || ip.is_empty() {
        return Ok(false);
    }
    let content = read_hosts_file(path).await?.unwrap_or_default();
    let Some(rewritten) = upsert_host_line(&content, mac, ip) else {
        return Ok(false);
    };
    write_file_atomically(path, &rewritten).await?;
    reload_dnsmasq_at(Path::new(RUNTIME_DIR), network_id).await;
    Ok(true)
}

/// Path-injectable combined replace used by unit tests: release the previous
/// MAC's reservation when it differs, then upsert the new MAC/IP mapping.
/// Same-MAC new-IP updates the existing line in place; an empty previous MAC
/// is a plain upsert; empty new MAC/IP never writes a malformed reservation;
/// delimiter/newline injection in any populated field returns a typed error.
#[cfg(test)]
pub(crate) async fn upsert_dhcp_host_replacing_at(
    path: &Path,
    network_id: &str,
    mac: &str,
    ip: &str,
    replace_mac: &str,
) -> Result<bool, ChvError> {
    validate_host_reservation_fields(mac, ip, replace_mac)?;
    let mac = mac.trim();
    let ip = ip.trim();
    let replace_mac = replace_mac.trim();
    if mac.is_empty() || ip.is_empty() {
        return Ok(false);
    }
    let original = read_hosts_file(path).await?.unwrap_or_default();
    let mut content = original.clone();
    if !replace_mac.is_empty() && !replace_mac.eq_ignore_ascii_case(mac) {
        if let Some(rewritten) = remove_host_line(&content, replace_mac) {
            content = rewritten;
        }
    }
    if let Some(rewritten) = upsert_host_line(&content, mac, ip) {
        content = rewritten;
    }
    if content == original {
        return Ok(false);
    }
    write_file_atomically(path, &content).await?;
    reload_dnsmasq_at(Path::new(RUNTIME_DIR), network_id).await;
    Ok(true)
}

/// Pure line filter for [`remove_dhcp_host`]: drop every reservation whose
/// first field is `mac` and return the rewritten contents, or `None` when
/// nothing matched. Kept pure so the matching/idempotency contract is unit
/// testable without touching the real state directory.
pub(crate) fn remove_host_line(content: &str, mac: &str) -> Option<String> {
    let mac = mac.trim();
    if mac.is_empty() {
        return None;
    }
    let mut rewritten = String::with_capacity(content.len());
    let mut removed = false;
    for line_with_ending in content.split_inclusive('\n') {
        let line = line_with_ending.trim_end_matches(['\n', '\r']);
        let entry_mac = line.split(',').next().unwrap_or_default().trim();
        if entry_mac.eq_ignore_ascii_case(mac) {
            removed = true;
        } else {
            rewritten.push_str(line_with_ending);
        }
    }
    removed.then_some(rewritten)
}

/// Atomic replacement for a test-managed hosts file: write a sibling temp
/// file, fsync it, rename over the target, then fsync the directory so the
/// rename survives a crash. The temp file is removed on any failure.
#[cfg(test)]
async fn write_file_atomically(path: &Path, content: &str) -> Result<(), ChvError> {
    write_file_bytes_atomically(path, content.as_bytes()).await
}

async fn write_file_bytes_atomically(path: &Path, content: &[u8]) -> Result<(), ChvError> {
    let dir = path.parent().unwrap_or(Path::new(STATE_DIR));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "dnsmasq.hosts".to_string());
    let tmp = dir.join(format!(
        ".{file_name}.tmp.{}.{}.{}",
        std::process::id(),
        chv_common::now_unix_ms(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await
            .map_err(|e| ChvError::Io {
                path: tmp.to_string_lossy().to_string(),
                source: e,
            })?;
        file.write_all(content).await.map_err(|e| ChvError::Io {
            path: tmp.to_string_lossy().to_string(),
            source: e,
        })?;
        file.sync_all().await.map_err(|e| ChvError::Io {
            path: tmp.to_string_lossy().to_string(),
            source: e,
        })?;
        drop(file);

        tokio::fs::rename(&tmp, path)
            .await
            .map_err(|e| ChvError::Io {
                path: path.to_string_lossy().to_string(),
                source: e,
            })?;
        // fsync the directory that actually holds the file so the rename is
        // durable. (Not the global state dir: this is also the path used by
        // the tempdir-backed unit tests.)
        let dir_handle = tokio::fs::File::open(dir).await.map_err(|e| ChvError::Io {
            path: dir.to_string_lossy().to_string(),
            source: e,
        })?;
        dir_handle.sync_all().await.map_err(|e| ChvError::Io {
            path: dir.to_string_lossy().to_string(),
            source: e,
        })
    }
    .await;

    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result
}

pub(crate) async fn sync_dir(dir: &Path) -> Result<(), ChvError> {
    match tokio::fs::File::open(dir).await {
        Ok(handle) => handle.sync_all().await.map_err(|e| ChvError::Io {
            path: dir.to_string_lossy().to_string(),
            source: e,
        }),
        Err(e) => Err(ChvError::Io {
            path: dir.to_string_lossy().to_string(),
            source: e,
        }),
    }
}

async fn remove_file_durable(path: &Path) -> Result<(), ChvError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(ChvError::Io {
                path: path.to_string_lossy().to_string(),
                source: e,
            })
        }
    }
    if let Some(parent) = path.parent() {
        sync_dir(parent).await?;
    }
    Ok(())
}

pub(crate) async fn is_dnsmasq_running_at(runtime_dir: &Path, network_id: &str) -> bool {
    let pid_file = runtime_dir.join(format!("dnsmasq-{}.pid", network_id));
    let Ok(pid_str) = tokio::fs::read_to_string(&pid_file).await else {
        return false;
    };
    let Ok(pid) = pid_str.trim().parse::<i32>() else {
        return false;
    };
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub(crate) async fn reload_dnsmasq_at(runtime_dir: &Path, network_id: &str) {
    let pid_file = runtime_dir.join(format!("dnsmasq-{}.pid", network_id));
    let Ok(pid_str) = tokio::fs::read_to_string(&pid_file).await else {
        return;
    };
    let _ = Command::new("kill")
        .args(["-HUP", pid_str.trim()])
        .output()
        .await;
}

/// Interface name recorded in a dnsmasq scope.
///
/// An existing config is the source of truth during upgrades: it records the
/// interface the scope was created against. A first-time scope derives the
/// same `br-*` name as the executor
/// ([`chv_common::bridge_name_for_network`]), which truncates and hashes ids
/// that do not fit the 15-character IFNAMSIZ limit. `format!("br-{network_id}")`
/// is NOT equivalent once ids exceed 12 characters.
fn interface_name_for_network(existing: &str, network_id: &str) -> String {
    existing
        .lines()
        .find(|l| l.starts_with("interface="))
        .and_then(|l| l.strip_prefix("interface="))
        .map(|s| s.to_string())
        .unwrap_or_else(|| chv_common::bridge_name_for_network(network_id))
}

pub async fn ensure_dhcp_scope(
    network_id: &str,
    cidr: &str,
    range_start: &str,
    range_end: &str,
    dns_servers: &[String],
    mtu: Option<u32>,
) -> Result<(), ChvError> {
    DhcpStore::default()
        .ensure_dhcp_scope(network_id, cidr, range_start, range_end, dns_servers, mtu)
        .await
}

impl DhcpStore {
    pub async fn ensure_dhcp_scope(
        &self,
        network_id: &str,
        cidr: &str,
        range_start: &str,
        range_end: &str,
        dns_servers: &[String],
        mtu: Option<u32>,
    ) -> Result<(), ChvError> {
        // Canonical safe-id validation (shared with Core/agent/control-plane).
        validate_network_id(network_id)?;

        if cidr.is_empty() || range_start.is_empty() || range_end.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "dhcp_scope".to_string(),
                reason: "cidr, range_start, and range_end are required".to_string(),
            });
        }
        if let Some(mtu) = mtu {
            if !(1280..=9000).contains(&mtu) {
                return Err(ChvError::InvalidArgument {
                    field: "mtu".to_string(),
                    reason: format!("mtu {mtu} is outside the valid range 1280-9000"),
                });
            }
        }

        // Validate IPs
        if range_start.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(ChvError::InvalidArgument {
                field: "range_start".to_string(),
                reason: format!("invalid IPv4 address: '{}'", range_start),
            });
        }
        if range_end.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(ChvError::InvalidArgument {
                field: "range_end".to_string(),
                reason: format!("invalid IPv4 address: '{}'", range_end),
            });
        }

        // Validate range ordering and subnet membership
        validate_dhcp_range(cidr, range_start, range_end)?;

        let netmask = cidr_to_netmask(cidr)?;

        tokio::fs::create_dir_all(&self.runtime_dir)
            .await
            .map_err(|e| ChvError::Io {
                path: self.runtime_dir.to_string_lossy().to_string(),
                source: e,
            })?;
        self.ensure_state_dir().await?;
        // Serialize the scope config + hosts-file creation/reload with every
        // other hosts-file or DNS-scope mutation for this network (in-process
        // mutex + OS flock on the shared lock file).
        let _guard = self.acquire_guard(network_id).await?;

        let conf = self.conf_path(network_id);
        let hosts = self.hosts_path(network_id);

        // Read existing config to detect if scope changed. Preserve DNS lines
        // from a prior EnsureDnsScope on the shared conf file, while rendering
        // the complete expected config so any semantic delta (including an
        // MTU-only option-26 change) rewrites and reloads dnsmasq.
        let existing = read_hosts_file(&conf).await?.unwrap_or_default();
        self.scope_write_delay().await;

        // Reuse the name already recorded in the config; otherwise derive the
        // same IFNAMSIZ-safe bridge name the executor creates.
        let bridge_name = interface_name_for_network(&existing, network_id);

        // Derive gateway from CIDR (first usable IP)
        let gateway = derive_gateway(cidr).unwrap_or_default();

        // Use provided DNS servers or default
        let dns_option = if dns_servers.is_empty() {
            "1.1.1.1".to_string()
        } else {
            dns_servers.join(",")
        };
        let config = render_dhcp_scope_config(&DhcpScopeConfig {
            existing: &existing,
            bridge_name: &bridge_name,
            range_start,
            range_end,
            netmask: &netmask,
            gateway: &gateway,
            dns_option: &dns_option,
            hosts: &hosts.to_string_lossy(),
            mtu,
        });

        if existing == config && is_dnsmasq_running_at(&self.runtime_dir, network_id).await {
            info!(network_id = %network_id, "DHCP scope unchanged, skipping reload");
            return Ok(());
        }

        let mut written = Vec::new();
        if let Err(error) = self
            .snapshot_and_write_scope_file_checked(&conf, config.as_bytes(), &mut written)
            .await
        {
            return Err(self.rollback_scope_failure(&written, error).await);
        }
        // Ensure hosts file exists without ever truncating reservations.
        if read_optional_bytes(&hosts).await?.is_none() {
            if let Err(error) = self
                .snapshot_and_write_scope_file_checked(&hosts, b"", &mut written)
                .await
            {
                return Err(self.rollback_scope_failure(&written, error).await);
            }
        }

        if is_dnsmasq_running_at(&self.runtime_dir, network_id).await {
            // Reload running instance
            reload_dnsmasq_at(&self.runtime_dir, network_id).await;
            info!(network_id = %network_id, "DHCP scope updated, dnsmasq reloaded");
        } else if let Err(error) = self.spawn_dnsmasq(network_id).await {
            // Start failure must restore the exact prior config/hosts bytes
            // (or remove newly-created files) and report any rollback failure
            // alongside the original start error.
            return Err(self.rollback_scope_failure(&written, error).await);
        } else {
            info!(network_id = %network_id, "DHCP scope applied, dnsmasq started");
        }

        Ok(())
    }
}

struct DhcpScopeConfig<'a> {
    existing: &'a str,
    bridge_name: &'a str,
    range_start: &'a str,
    range_end: &'a str,
    netmask: &'a str,
    gateway: &'a str,
    dns_option: &'a str,
    hosts: &'a str,
    mtu: Option<u32>,
}

/// Rebuild a DHCP scope config without dropping DNS scope lines from the
/// shared `dnsmasq-<network>.conf`. DHCP option 26 is derived solely from the
/// requested effective MTU: Some(mtu) emits/replaces it, None removes it.
fn render_dhcp_scope_config(input: &DhcpScopeConfig<'_>) -> String {
    let DhcpScopeConfig {
        existing,
        bridge_name,
        range_start,
        range_end,
        netmask,
        gateway,
        dns_option,
        hosts,
        mtu,
    } = *input;
    let dns_enabled = existing.lines().any(|line| {
        line.trim() == "port=53" || line.starts_with("server=") || line.starts_with("address=/")
    });
    let port = if dns_enabled { "port=53" } else { "port=0" };
    let mtu_line = match mtu {
        Some(mtu) => format!("dhcp-option=26,{mtu}\n"),
        None => String::new(),
    };
    let mut config = format!(
        "interface={}\nbind-interfaces\n{}\ndhcp-range={},{},{},12h\ndhcp-option=3,{}\ndhcp-option=6,{}\n{}dhcp-hostsfile={}\nexcept-interface=lo\nno-resolv\n",
        bridge_name, port, range_start, range_end, netmask, gateway, dns_option, mtu_line, hosts
    );
    for line in existing.lines() {
        if line.starts_with("server=") || line.starts_with("address=/") {
            config.push_str(line);
            config.push('\n');
        }
    }
    config
}

fn validate_dhcp_range(cidr: &str, range_start: &str, range_end: &str) -> Result<(), ChvError> {
    // Parse the subnet CIDR
    let (ip_str, prefix_str) = cidr
        .split_once('/')
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid CIDR notation: '{}'", cidr),
        })?;

    let prefix: u8 = prefix_str.parse().map_err(|_| ChvError::InvalidArgument {
        field: "cidr".to_string(),
        reason: format!("invalid prefix in CIDR: '{}'", cidr),
    })?;

    if prefix > 32 {
        return Err(ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("prefix {} exceeds 32", prefix),
        });
    }

    let subnet_ip: std::net::Ipv4Addr = ip_str.parse().map_err(|_| ChvError::InvalidArgument {
        field: "cidr".to_string(),
        reason: format!("invalid IP in CIDR: '{}'", cidr),
    })?;

    let start: std::net::Ipv4Addr = range_start.parse().map_err(|_| ChvError::InvalidArgument {
        field: "range_start".to_string(),
        reason: format!("invalid IPv4 address: '{}'", range_start),
    })?;
    let end: std::net::Ipv4Addr = range_end.parse().map_err(|_| ChvError::InvalidArgument {
        field: "range_end".to_string(),
        reason: format!("invalid IPv4 address: '{}'", range_end),
    })?;

    let start_u32 = u32::from(start);
    let end_u32 = u32::from(end);

    // Range must not be empty (start must be strictly less than end)
    if start_u32 >= end_u32 {
        return Err(ChvError::InvalidArgument {
            field: "dhcp_range".to_string(),
            reason: format!(
                "range_start '{}' must be less than range_end '{}'",
                range_start, range_end
            ),
        });
    }

    // Compute network/broadcast from CIDR
    let mask: u32 = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    let subnet_u32 = u32::from(subnet_ip);
    let network = subnet_u32 & mask;
    let broadcast = network | !mask;

    // Both endpoints must be within the subnet (exclusive of network and broadcast addresses)
    if start_u32 <= network {
        return Err(ChvError::InvalidArgument {
            field: "range_start".to_string(),
            reason: format!(
                "range_start '{}' is at or before the network address of '{}'",
                range_start, cidr
            ),
        });
    }
    if end_u32 >= broadcast {
        return Err(ChvError::InvalidArgument {
            field: "range_end".to_string(),
            reason: format!(
                "range_end '{}' is at or beyond the broadcast address of '{}'",
                range_end, cidr
            ),
        });
    }

    // Derive gateway (network + 1) and ensure range does not include it
    let gateway_u32 = network + 1;
    if start_u32 <= gateway_u32 && gateway_u32 <= end_u32 {
        return Err(ChvError::InvalidArgument {
            field: "dhcp_range".to_string(),
            reason: format!(
                "DHCP range '{}-{}' overlaps with the gateway address in subnet '{}'",
                range_start, range_end, cidr
            ),
        });
    }

    Ok(())
}

fn cidr_to_netmask(cidr: &str) -> Result<String, ChvError> {
    let prefix: u8 = cidr
        .split('/')
        .nth(1)
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid CIDR notation: '{}'", cidr),
        })?;

    if prefix > 32 {
        return Err(ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("prefix {} exceeds 32", prefix),
        });
    }

    let mask: u32 = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    Ok(format!(
        "{}.{}.{}.{}",
        (mask >> 24) & 0xFF,
        (mask >> 16) & 0xFF,
        (mask >> 8) & 0xFF,
        mask & 0xFF,
    ))
}

fn derive_gateway(cidr: &str) -> Option<String> {
    let (ip_str, prefix_str) = cidr.split_once('/')?;
    let prefix: u8 = prefix_str.parse().ok()?;
    let ip: std::net::Ipv4Addr = ip_str.parse().ok()?;
    let mask: u32 = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    let network = u32::from(ip) & mask;
    let gateway = std::net::Ipv4Addr::from(network + 1);
    Some(gateway.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dhcp_hostsfile_is_persistent_not_runtime() {
        // rc.8 B9 follow-up: an nwd restart wipes RuntimeDirectory, so a hosts
        // file under /run would silently drop every MAC→IP reservation.
        let path = hosts_path("eac319350ba9fff7b0b957aedef20ba6");
        assert_eq!(
            path,
            PathBuf::from("/var/lib/chv/nwd/dhcp/dnsmasq-eac319350ba9fff7b0b957aedef20ba6.hosts")
        );
        assert!(path.starts_with(STATE_DIR));
        assert!(!path.starts_with(RUNTIME_DIR));
    }

    #[test]
    fn test_cidr_to_netmask() {
        assert_eq!(cidr_to_netmask("10.0.0.0/24").unwrap(), "255.255.255.0");
        assert_eq!(cidr_to_netmask("10.0.0.0/16").unwrap(), "255.255.0.0");
        assert_eq!(cidr_to_netmask("10.0.0.0/8").unwrap(), "255.0.0.0");
        assert_eq!(cidr_to_netmask("10.0.0.0/32").unwrap(), "255.255.255.255");
        assert!(cidr_to_netmask("10.0.0.0").is_err());
    }

    #[test]
    fn test_validate_dhcp_range_valid() {
        // Normal range well within a /24 subnet (skips .1 gateway)
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.10", "10.0.0.200").is_ok());
    }

    #[test]
    fn test_validate_dhcp_range_start_not_less_than_end() {
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.100", "10.0.0.50").is_err());
        // Equal start and end is also invalid
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.50", "10.0.0.50").is_err());
    }

    #[test]
    fn test_validate_dhcp_range_outside_subnet() {
        // range_start is in a different subnet
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.1.10", "10.0.1.200").is_err());
        // range_end is at the broadcast address
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.10", "10.0.0.255").is_err());
        // range_start is at/before the network address
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.0", "10.0.0.200").is_err());
    }

    #[test]
    fn test_validate_dhcp_range_overlaps_gateway() {
        // Gateway is 10.0.0.1 — range must not include it
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.1", "10.0.0.100").is_err());
        // Range starts after gateway: OK
        assert!(validate_dhcp_range("10.0.0.0/24", "10.0.0.2", "10.0.0.100").is_ok());
    }

    #[test]
    fn test_derive_gateway_canonical_cidr() {
        assert_eq!(derive_gateway("10.0.0.0/24"), Some("10.0.0.1".to_string()));
        assert_eq!(
            derive_gateway("192.168.1.0/24"),
            Some("192.168.1.1".to_string())
        );
    }

    #[test]
    fn test_derive_gateway_non_canonical_cidr() {
        // Non-canonical: host bits set. Gateway should still be network+1.
        assert_eq!(derive_gateway("10.0.0.5/24"), Some("10.0.0.1".to_string()));
        assert_eq!(
            derive_gateway("172.16.3.200/16"),
            Some("172.16.0.1".to_string())
        );
    }

    #[test]
    fn dhcp_validate_network_id_matches_canonical_safe_id_parity_vectors() {
        let valid_128 = "a".repeat(128);
        let invalid_129 = "a".repeat(129);
        for (id, valid) in [
            (".", false),
            ("..", false),
            ("a..b", false),
            ("net:1", false),
            (valid_128.as_str(), true),
            (invalid_129.as_str(), false),
        ] {
            assert_eq!(
                validate_network_id(id).is_ok(),
                valid,
                "DHCP validate_network_id({id:?}) must match canonical safe-id"
            );
            assert_eq!(
                validate_network_id(id).is_ok(),
                chv_common::validate_safe_id(id).is_ok()
            );
        }
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_rejects_path_traversal_network_id() {
        let result = ensure_dhcp_scope(
            "../../../etc",
            "192.168.1.0/24",
            "192.168.1.100",
            "192.168.1.200",
            &[],
            None,
        )
        .await;
        assert!(
            result.is_err(),
            "path traversal network_id must be rejected"
        );
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_rejects_semicolon_injection() {
        let result = ensure_dhcp_scope(
            "net1;rm -rf /",
            "192.168.1.0/24",
            "192.168.1.100",
            "192.168.1.200",
            &[],
            None,
        )
        .await;
        assert!(
            result.is_err(),
            "shell-injection network_id must be rejected"
        );
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_writes_config_and_hosts_atomically_and_preserves_existing_on_failure(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-atomic";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        tokio::fs::write(&conf, "old-conf\n").await.unwrap();
        tokio::fs::write(&hosts, "old-hosts\n").await.unwrap();

        store.fail_next_hosts_write();
        let err = store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                None,
            )
            .await
            .expect_err("injected scope-config write failure must abort");
        assert!(matches!(err, ChvError::Io { .. }), "got {err:?}");
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "old-conf\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(&hosts).await.unwrap(),
            "old-hosts\n"
        );
        assert_no_atomic_temp_files(store.runtime_dir()).await;
        assert_no_atomic_temp_files(store.state_dir()).await;

        // The same atomic writer replaces both targets cleanly on success and
        // leaves no temp siblings behind.
        store
            .write_hosts_checked(&conf, "new-conf\n")
            .await
            .unwrap();
        store
            .write_hosts_checked(&hosts, "new-hosts\n")
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "new-conf\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(&hosts).await.unwrap(),
            "new-hosts\n"
        );
        assert_no_atomic_temp_files(store.runtime_dir()).await;
        assert_no_atomic_temp_files(store.state_dir()).await;

        store.fail_next_hosts_write();
        let err = store
            .write_hosts_checked(&hosts, "must-not-land\n")
            .await
            .expect_err("injected hosts write failure must abort");
        assert!(matches!(err, ChvError::Io { .. }), "got {err:?}");
        assert_eq!(
            tokio::fs::read_to_string(&hosts).await.unwrap(),
            "new-hosts\n",
            "failed atomic write must preserve the prior hosts contents"
        );
        assert_no_atomic_temp_files(store.state_dir()).await;
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_second_write_failure_restores_prior_config() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-second-write";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        tokio::fs::write(&conf, "old-conf\n").await.unwrap();
        assert!(!hosts.exists());
        // Write #1 replaces conf, write #2 creates hosts and fails.
        store.fail_hosts_write_on_call(2);
        let err = store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                None,
            )
            .await
            .expect_err("second scope write failure must abort");
        assert!(matches!(err, ChvError::Io { .. }), "got {err:?}");
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "old-conf\n",
            "the already-written conf must be restored when the hosts write fails"
        );
        assert!(
            !hosts.exists(),
            "the failed hosts write must not leave a newly-created file"
        );
        assert_no_atomic_temp_files(store.runtime_dir()).await;
        assert_no_atomic_temp_files(store.state_dir()).await;
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_start_failure_restores_prior_files_or_removes_new_ones() {
        // Newly-created files are removed on dnsmasq start failure.
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-start-new";
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        store.fail_next_dnsmasq_start();
        let err = store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                None,
            )
            .await
            .expect_err("injected start failure must abort");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "got {err:?}"
        );
        assert!(!conf.exists(), "new conf must be removed on rollback");
        assert!(!hosts.exists(), "new hosts must be removed on rollback");
        assert_no_atomic_temp_files(store.runtime_dir()).await;
        assert_no_atomic_temp_files(store.state_dir()).await;

        // Pre-existing files are restored byte-for-byte.
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-start-old";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        tokio::fs::write(&conf, "prior-conf\n").await.unwrap();
        tokio::fs::write(&hosts, "prior-hosts\n").await.unwrap();
        store.fail_next_dnsmasq_start();
        let err = store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                None,
            )
            .await
            .expect_err("injected start failure must abort");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "prior-conf\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(&hosts).await.unwrap(),
            "prior-hosts\n"
        );
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_start_failure_reports_combined_rollback_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-rollback-combined";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        tokio::fs::write(&conf, "old-conf\n").await.unwrap();
        // Rollback reverses writes: hosts removal (fails), conf restore (ok).
        store.fail_rollback_write_on_call(1);
        store.fail_next_dnsmasq_start();
        let err = store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                None,
            )
            .await
            .expect_err("injected start failure must abort");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "the original typed error code must be preserved: {err:?}"
        );
        let detail = err.to_string();
        assert!(
            detail.contains("injected dnsmasq start failure"),
            "original start failure must be surfaced: {detail}"
        );
        assert!(
            detail.contains("rollback also failed"),
            "rollback failure summary must be surfaced: {detail}"
        );
        assert!(
            detail.contains("injected rollback write failure"),
            "the exact failed rollback must be surfaced: {detail}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "old-conf\n",
            "the conf restore that succeeded must have landed"
        );
        assert!(
            hosts.exists(),
            "the failed hosts rollback must leave truthful new state, not claim removal"
        );
    }

    #[tokio::test]
    async fn start_dnsmasq_with_config_rolls_back_conf_and_hosts_on_start_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-start-dnsmasq-config";
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        store.fail_next_dnsmasq_start();
        let err = store
            .start_dnsmasq_with_config(network_id, "interface=br-x\nport=0\n")
            .await
            .expect_err("injected start failure must abort");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "got {err:?}"
        );
        assert!(!conf.exists(), "new conf must be removed");
        assert!(!hosts.exists(), "new hosts must be removed");

        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        tokio::fs::write(&conf, "old-conf\n").await.unwrap();
        tokio::fs::write(&hosts, "old-hosts\n").await.unwrap();
        store.fail_next_dnsmasq_start();
        let err = store
            .start_dnsmasq_with_config(network_id, "interface=br-x\nport=0\n")
            .await
            .expect_err("injected start failure must abort");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "old-conf\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(&hosts).await.unwrap(),
            "old-hosts\n"
        );
    }

    async fn assert_no_atomic_temp_files(dir: &Path) {
        let mut entries = tokio::fs::read_dir(dir).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.contains(".tmp."),
                "atomic write left temporary file behind: {name}"
            );
        }
    }

    #[test]
    fn interface_name_matches_the_executor_bridge_for_128_bit_ids() {
        let network_id = "0123456789abcdef0123456789abcdef";
        let name = interface_name_for_network("", network_id);
        assert_eq!(name, chv_common::bridge_name_for_network(network_id));
        assert_eq!(name.len(), 15, "must fit IFNAMSIZ: {name}");
        assert_ne!(name, format!("br-{network_id}"));
    }

    #[test]
    fn interface_name_reuses_the_recorded_config_value() {
        let existing = "interface=br-legacy0\nbind-interfaces\n";
        assert_eq!(
            interface_name_for_network(existing, "0123456789abcdef0123456789abcdef"),
            "br-legacy0"
        );
    }

    // ----- #792: per-NIC DHCP reservation release on VM delete ----------

    #[test]
    fn remove_host_line_drops_only_the_matching_mac() {
        let content = "02:00:00:00:00:01,10.0.1.10,vm-a\n02:00:00:00:00:02,10.0.1.11,vm-b\n";
        let rewritten = remove_host_line(content, "02:00:00:00:00:01").expect("match");
        assert_eq!(
            rewritten, "02:00:00:00:00:02,10.0.1.11,vm-b\n",
            "only the matching MAC line is dropped; the other is preserved"
        );
    }

    #[test]
    fn remove_host_line_is_idempotent_after_removal() {
        let content = "02:00:00:00:00:02,10.0.1.11,vm-b\n";
        assert!(
            remove_host_line(content, "02:00:00:00:00:01").is_none(),
            "an already-removed MAC matches nothing"
        );
        assert!(
            remove_host_line(content, "").is_none(),
            "an empty MAC is an explicit no-op"
        );
    }

    #[tokio::test]
    async fn remove_dhcp_host_at_removes_only_matching_mac_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dnsmasq-net-1.hosts");
        tokio::fs::write(
            &path,
            "02:00:00:00:00:01,10.0.1.10,vm-a\n02:00:00:00:00:02,10.0.1.11,vm-b\n",
        )
        .await
        .unwrap();

        assert!(remove_dhcp_host_at(&path, "net-1", "02:00:00:00:00:01")
            .await
            .unwrap());
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:02,10.0.1.11,vm-b\n"
        );

        // Duplicate detach (or a retried delete): already gone -> no-op.
        assert!(!remove_dhcp_host_at(&path, "net-1", "02:00:00:00:00:01")
            .await
            .unwrap());
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:02,10.0.1.11,vm-b\n",
            "the idempotent retry leaves the file untouched"
        );
    }

    #[tokio::test]
    async fn remove_dhcp_host_at_missing_file_is_a_successful_noop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dnsmasq-net-absent.hosts");
        assert!(
            !remove_dhcp_host_at(&path, "net-absent", "02:00:00:00:00:01")
                .await
                .unwrap()
        );
    }

    #[test]
    fn upsert_host_line_updates_same_mac_new_ip_and_inserts_new_mac() {
        let content = "02:00:00:00:00:01,10.0.1.10,vm-a\n";
        let updated = upsert_host_line(content, "02:00:00:00:00:01", "10.0.1.20")
            .expect("same-MAC new-IP must rewrite the reservation");
        assert_eq!(updated, "02:00:00:00:00:01,10.0.1.20\n");

        let added = upsert_host_line(content, "02:00:00:00:00:02", "10.0.1.11")
            .expect("new MAC must be appended");
        assert_eq!(
            added,
            "02:00:00:00:00:01,10.0.1.10,vm-a\n02:00:00:00:00:02,10.0.1.11\n"
        );
    }

    #[test]
    fn upsert_host_line_is_idempotent_and_refuses_empty_inputs() {
        let content = "02:00:00:00:00:01,10.0.1.10\n";
        assert!(upsert_host_line(content, "02:00:00:00:00:01", "10.0.1.10").is_none());
        assert!(upsert_host_line(content, "", "10.0.1.10").is_none());
        assert!(upsert_host_line(content, "02:00:00:00:00:01", "").is_none());
        assert!(upsert_host_line(content, "02:00:00:00:00:01", "  ").is_none());
        assert!(upsert_host_line(
            content,
            "02:00:00:00:00:01",
            "10.0.1.10\n02:00:00:00:00:00:03,10.0.1.99"
        )
        .is_none());
        assert!(upsert_host_line(content, "02:00:00:00:00:01,evil", "10.0.1.10").is_none());
    }

    #[tokio::test]
    async fn upsert_dhcp_host_at_updates_same_mac_and_ignores_empty_reservations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dnsmasq-net-1.hosts");
        tokio::fs::write(&path, "02:00:00:00:00:01,10.0.1.10,vm-a\n")
            .await
            .unwrap();

        assert!(
            !upsert_dhcp_host_at(&path, "net-1", "", "10.0.1.9")
                .await
                .unwrap(),
            "empty MAC must never emit a malformed reservation"
        );
        assert!(
            !upsert_dhcp_host_at(&path, "net-1", "02:00:00:00:00:01", "")
                .await
                .unwrap(),
            "empty IP must never emit a malformed reservation"
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:01,10.0.1.10,vm-a\n"
        );

        assert!(
            upsert_dhcp_host_at(&path, "net-1", "02:00:00:00:00:01", "10.0.1.20")
                .await
                .unwrap(),
            "same MAC with a new IP must update the reservation"
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:01,10.0.1.20\n"
        );
        assert!(
            !upsert_dhcp_host_at(&path, "net-1", "02:00:00:00:00:01", "10.0.1.20")
                .await
                .unwrap(),
            "repeating the same reservation is an idempotent no-op"
        );
    }

    #[tokio::test]
    async fn upsert_dhcp_host_replacing_at_replaces_old_mac_and_updates_same_mac_ip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dnsmasq-net-replace.hosts");
        tokio::fs::write(
            &path,
            "02:00:00:00:00:01,10.0.1.10,vm-a\n02:00:00:00:00:99,10.0.1.99,vm-other\n",
        )
        .await
        .unwrap();

        // Different replacement MAC: drop the old reservation and insert the
        // new MAC/IP, preserving unrelated reservations byte-for-byte.
        assert!(upsert_dhcp_host_replacing_at(
            &path,
            "net-replace",
            "02:00:00:00:00:02",
            "10.0.1.20",
            "02:00:00:00:00:01",
        )
        .await
        .unwrap());
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:99,10.0.1.99,vm-other\n02:00:00:00:00:02,10.0.1.20\n",
            "old MAC reservation must be removed while unrelated entries survive"
        );

        // Same MAC with a new IP: update the existing reservation in place.
        assert!(upsert_dhcp_host_replacing_at(
            &path,
            "net-replace",
            "02:00:00:00:00:02",
            "10.0.1.30",
            "02:00:00:00:00:02",
        )
        .await
        .unwrap());
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:99,10.0.1.99,vm-other\n02:00:00:00:00:02,10.0.1.30\n",
            "same-MAC new-IP must replace the old reservation, not add a duplicate"
        );
        assert!(
            !tokio::fs::read_to_string(&path)
                .await
                .unwrap()
                .contains("10.0.1.10"),
            "old IP must no longer be reserved"
        );
    }

    #[tokio::test]
    async fn upsert_dhcp_host_replacing_at_refuses_empty_and_malformed_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dnsmasq-net-empty.hosts");
        let original = "02:00:00:00:00:01,10.0.1.10,vm-a\n";
        tokio::fs::write(&path, original).await.unwrap();

        assert!(
            !upsert_dhcp_host_replacing_at(
                &path,
                "net-empty",
                "",
                "10.0.1.20",
                "02:00:00:00:00:01",
            )
            .await
            .unwrap(),
            "empty new MAC must be a no-op"
        );
        assert!(
            !upsert_dhcp_host_replacing_at(
                &path,
                "net-empty",
                "02:00:00:00:00:02",
                "",
                "02:00:00:00:00:01",
            )
            .await
            .unwrap(),
            "empty new IP must be a no-op"
        );
        assert!(
            !upsert_dhcp_host_replacing_at(
                &path,
                "net-empty",
                "02:00:00:00:00:02",
                "  ",
                "02:00:00:00:00:01",
            )
            .await
            .unwrap(),
            "whitespace IP must be a no-op"
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            original,
            "empty reservations must never rewrite or duplicate the hosts file"
        );
        let error = upsert_dhcp_host_replacing_at(
            &path,
            "net-empty",
            "02:00:00:00:00:02",
            "10.0.1.20",
            "02:00:00:00:00:01\nmalicious",
        )
        .await
        .expect_err("malformed replacement MAC must be rejected");
        assert!(matches!(error, ChvError::InvalidArgument { .. }));
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), original);
    }

    #[tokio::test]
    async fn remove_dhcp_host_empty_mac_is_a_noop() {
        // The public entry point short-circuits before touching the FS, so a
        // legacy caller's empty MAC never turns a detach into a failure.
        assert!(!remove_dhcp_host("net-1", "").await.unwrap());
        assert!(!remove_dhcp_host("net-1", "   ").await.unwrap());
    }

    #[tokio::test]
    async fn remove_operations_do_not_create_a_missing_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing_state = dir.path().join("missing-state");
        let store = DhcpStore::new(&missing_state, dir.path().join("run"));
        store
            .remove_hosts("net-absent")
            .await
            .expect("network teardown must no-op when state dir is absent");
        assert!(
            !store
                .remove_dhcp_host("net-absent", "02:00:00:00:00:01")
                .await
                .expect("nic detach must no-op when state dir is absent"),
            "no reservation exists in a missing state dir"
        );
        assert!(
            !missing_state.exists(),
            "idempotent removal must not create the DHCP state directory"
        );
    }

    #[tokio::test]
    async fn remove_dhcp_host_rejects_path_traversal_network_id() {
        let err = remove_dhcp_host("../etc", "02:00:00:00:00:01")
            .await
            .expect_err("path traversal must be rejected");
        assert!(matches!(err, ChvError::InvalidArgument { .. }));
    }

    fn test_store(dir: &tempfile::TempDir) -> DhcpStore {
        DhcpStore::new(dir.path().join("state"), dir.path().join("run"))
    }

    #[test]
    fn ip_link_up_flag_parser_distinguishes_up_and_down() {
        let up = "9: tap-abc: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc fq_codel state UP";
        let down = "9: tap-abc: <BROADCAST,MULTICAST> mtu 1500 qdisc fq_codel state DOWN";
        assert!(crate::executor::LinuxExecutor::parse_ip_link_is_up(up));
        assert!(!crate::executor::LinuxExecutor::parse_ip_link_is_up(down));
    }

    #[tokio::test]
    async fn dhcp_hosts_write_failure_leaves_file_untouched_and_reports_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-write-fail";
        store
            .attach_host(network_id, "02:00:00:00:00:01", "10.0.0.10", "")
            .await
            .unwrap();
        let path = store.hosts_path(network_id);
        let before = tokio::fs::read_to_string(&path).await.unwrap();

        store.fail_next_hosts_write();
        let err = store
            .attach_host(network_id, "02:00:00:00:00:02", "10.0.0.11", "")
            .await
            .expect_err("injected hosts write failure must abort attach");
        assert!(matches!(err, ChvError::Io { .. }), "got {err:?}");
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            before,
            "failed write must not partially mutate the hosts file"
        );

        store.fail_next_hosts_write();
        let err = store
            .remove_dhcp_host(network_id, "02:00:00:00:00:01")
            .await
            .expect_err("injected detach write failure must be reported");
        assert!(matches!(err, ChvError::Io { .. }), "got {err:?}");
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), before);

        // A retry after the transient failure converges.
        assert!(store
            .remove_dhcp_host(network_id, "02:00:00:00:00:01")
            .await
            .unwrap());
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "");
    }

    #[tokio::test]
    async fn attach_host_rollback_restores_exact_bytes_and_targeted_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-rollback";
        let path = store.hosts_path(network_id);

        // New file: rollback removes the file entirely.
        let undo = store
            .attach_host(network_id, "02:00:00:00:00:01", "10.0.0.10", "")
            .await
            .unwrap();
        assert!(undo.is_mutated());
        assert!(path.exists());
        store.revert_attach_host(&undo).await.unwrap();
        assert!(!path.exists(), "newly-created hosts file must be removed");

        // Replace rollback restores the exact previous bytes (old MAC/IP).
        let original = "02:00:00:00:00:01,10.0.0.10,vm-a\n02:00:00:00:00:99,10.0.0.99,vm-z\n";
        tokio::fs::create_dir_all(store.state_dir()).await.unwrap();
        tokio::fs::write(&path, original).await.unwrap();
        let undo = store
            .attach_host(
                network_id,
                "02:00:00:00:00:02",
                "10.0.0.20",
                "02:00:00:00:00:01",
            )
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:99,10.0.0.99,vm-z\n02:00:00:00:00:02,10.0.0.20\n"
        );
        store.revert_attach_host(&undo).await.unwrap();
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), original);

        // An unrelated reservation landed between attach and rollback: the
        // reversible transaction removes only its own MAC and keeps the
        // unrelated reservation.
        let undo = store
            .attach_host(network_id, "02:00:00:00:00:03", "10.0.0.30", "")
            .await
            .unwrap();
        store
            .attach_host(network_id, "02:00:00:00:00:04", "10.0.0.40", "")
            .await
            .unwrap();
        store.revert_attach_host(&undo).await.unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(!after.contains("02:00:00:00:00:03"), "{after}");
        assert!(after.contains("02:00:00:00:00:04,10.0.0.40"), "{after}");
        assert!(after.contains("02:00:00:00:00:01,10.0.0.10"), "{after}");
    }

    #[tokio::test]
    async fn attach_host_rejects_delimiters_and_newlines_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-delim";
        let path = store.hosts_path(network_id);
        tokio::fs::create_dir_all(store.state_dir()).await.unwrap();
        tokio::fs::write(&path, "02:00:00:00:00:01,10.0.0.10\n")
            .await
            .unwrap();

        for (mac, ip, replace) in [
            ("02:00:00:00:00:02,evil", "10.0.0.20", ""),
            ("02:00:00:00:00:02\nevil", "10.0.0.20", ""),
            ("02:00:00:00:00:02", "10.0.0.20\nevil", ""),
            ("02:00:00:00:00:02", "10.0.0.20", "02:00:00:00:00:01,r"),
            ("02:00:00:00:00:02", "10.0.0.20", "02:00:00:00:00:01\r"),
        ] {
            let err = store
                .attach_host(network_id, mac, ip, replace)
                .await
                .expect_err("malformed reservation field must be rejected");
            assert!(
                matches!(err, ChvError::InvalidArgument { .. }),
                "got {err:?}"
            );
        }
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:01,10.0.0.10\n"
        );
        // Empty MAC/IP retains the legacy no-op behavior.
        let undo = store
            .attach_host(network_id, "", "10.0.0.20", "")
            .await
            .unwrap();
        assert!(!undo.is_mutated());
        let undo = store
            .attach_host(network_id, "02:00:00:00:00:02", "", "")
            .await
            .unwrap();
        assert!(!undo.is_mutated());
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "02:00:00:00:00:01,10.0.0.10\n"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_dhcp_hosts_mutations_are_serialized_without_lost_updates() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-concurrent";
        let path = store.hosts_path(network_id);
        let barrier = Arc::new(tokio::sync::Barrier::new(16));

        let mut tasks = Vec::new();
        for i in 0..16u8 {
            let store = store.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let mac = format!("02:00:00:00:01:{i:02x}");
                let ip = format!("10.0.1.{}", i + 10);
                let undo = store
                    .attach_host(network_id, &mac, &ip, "")
                    .await
                    .expect("concurrent attach must succeed");
                assert!(undo.is_mutated());
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let content = tokio::fs::read_to_string(&path).await.unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(
            lines.len(),
            16,
            "serialized read-modify-write must preserve every concurrent reservation: {content}"
        );
        for i in 0..16u8 {
            let mac = format!("02:00:00:00:01:{i:02x}");
            assert!(
                lines.iter().any(|line| line.starts_with(&mac)),
                "missing {mac} in {content}"
            );
        }

        // Concurrent detach of the first half + attach of eight replacements
        // must also compose under the same per-network lock.
        let barrier = Arc::new(tokio::sync::Barrier::new(16));
        let mut tasks = Vec::new();
        for i in 0..8u8 {
            let store = store.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let mac = format!("02:00:00:00:01:{i:02x}");
                assert!(store.remove_dhcp_host(network_id, &mac).await.unwrap());
            }));
        }
        for i in 0..8u8 {
            let store = store.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let mac = format!("02:00:00:00:02:{i:02x}");
                let ip = format!("10.0.2.{}", i + 10);
                store
                    .attach_host(network_id, &mac, &ip, "")
                    .await
                    .expect("concurrent add must succeed");
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let content = tokio::fs::read_to_string(&path).await.unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 16, "expected 8 remaining + 8 added: {content}");
        for i in 0..8u8 {
            let removed = format!("02:00:00:00:01:{i:02x}");
            assert!(!lines.iter().any(|line| line.starts_with(&removed)));
            let kept = format!("02:00:00:00:01:{:02x}", i + 8);
            assert!(lines.iter().any(|line| line.starts_with(&kept)));
            let added = format!("02:00:00:00:02:{i:02x}");
            assert!(lines.iter().any(|line| line.starts_with(&added)));
        }
    }

    // ---- #1252b: DHCP option 26 / effective network MTU ----

    #[test]
    fn render_dhcp_scope_config_renders_replaces_and_removes_option_26() {
        let existing = "interface=br-mtu\nport=53\nserver=1.1.1.1\ndhcp-option=26,1380\naddress=/vm.example/10.0.0.5\n";
        let render = |mtu| {
            render_dhcp_scope_config(&DhcpScopeConfig {
                existing,
                bridge_name: "br-mtu",
                range_start: "10.0.0.10",
                range_end: "10.0.0.20",
                netmask: "255.255.255.0",
                gateway: "10.0.0.1",
                dns_option: "1.1.1.1",
                hosts: "/var/lib/chv/nwd/dhcp/dnsmasq-net-mtu.hosts",
                mtu,
            })
        };

        let emitted = render(Some(1400));
        assert!(
            emitted.lines().any(|line| line == "dhcp-option=26,1400"),
            "{emitted}"
        );
        assert!(
            !emitted.contains("dhcp-option=26,1380"),
            "the old option 26 must be replaced, not duplicated: {emitted}"
        );
        assert_eq!(
            emitted
                .lines()
                .filter(|line| line.starts_with("dhcp-option=26,"))
                .count(),
            1
        );
        // DNS scope lines on the shared config survive the DHCP rewrite.
        assert!(emitted.contains("port=53\n"));
        assert!(emitted.contains("server=1.1.1.1\n"));
        assert!(emitted.contains("address=/vm.example/10.0.0.5\n"));

        let added = render(Some(1500));
        assert!(added.lines().any(|line| line == "dhcp-option=26,1500"));

        let removed = render(None);
        assert!(
            !removed.contains("dhcp-option=26,"),
            "None must remove the option 26 line: {removed}"
        );
        assert!(removed.contains("port=53\n"));
        assert!(removed.contains("server=1.1.1.1\n"));
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_rejects_out_of_range_mtu_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-mtu-invalid";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        tokio::fs::write(&conf, "old-conf\n").await.unwrap();

        for invalid in [0, 1, 1279, 9001] {
            let err = store
                .ensure_dhcp_scope(
                    network_id,
                    "10.0.0.0/24",
                    "10.0.0.10",
                    "10.0.0.20",
                    &[],
                    Some(invalid),
                )
                .await
                .expect_err("out-of-range DHCP MTU must fail closed");
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "invalid DHCP MTU {invalid} must be rejected, got {err:?}"
            );
        }
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            "old-conf\n",
            "validation failure must not rewrite the shared config"
        );
        assert!(!hosts.exists(), "validation failure must not create hosts");
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_rolls_back_option_26_changes_on_start_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-mtu-rollback";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let hosts = store.hosts_path(network_id);
        let prior = "interface=br-prior\nport=53\nserver=1.1.1.1\ndhcp-range=10.0.0.10,10.0.0.20,255.255.255.0,12h\ndhcp-option=26,1380\nno-resolv\n";
        tokio::fs::write(&conf, prior).await.unwrap();
        tokio::fs::write(&hosts, "02:00:00:00:00:01,10.0.0.10\n")
            .await
            .unwrap();

        store.fail_next_dnsmasq_start();
        let err = store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                Some(1400),
            )
            .await
            .expect_err("injected dnsmasq start failure must roll back");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            prior,
            "a failed MTU-only scope rewrite must restore the prior option 26 config"
        );
        assert_eq!(
            tokio::fs::read_to_string(&hosts).await.unwrap(),
            "02:00:00:00:00:01,10.0.0.10\n"
        );
    }

    #[tokio::test]
    async fn ensure_dhcp_scope_mtu_only_change_rewrites_and_reloads_running_dnsmasq() {
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        async fn wait_for_marker(marker: &Path) {
            for _ in 0..100 {
                if tokio::fs::try_exists(marker).await.unwrap_or(false) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("dnsmasq reload SIGHUP was not observed");
        }

        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir);
        let network_id = "net-scope-mtu-delta";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        let marker = dir.path().join("hup-marker");
        let script = r#"trap 'touch "$1"' HUP; while true; do sleep 0.05; done"#;
        let child = std::process::Command::new("sh")
            .args(["-c", script, "sh", marker.to_str().unwrap()])
            .spawn()
            .unwrap();
        let pid = child.id();
        let _child = ChildGuard(child);
        tokio::fs::write(store.pid_path(network_id), pid.to_string())
            .await
            .unwrap();

        // Establish option 26 1380 and prove a reload happened.
        store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                Some(1380),
            )
            .await
            .unwrap();
        let initial = tokio::fs::read_to_string(&conf).await.unwrap();
        assert!(initial.lines().any(|line| line == "dhcp-option=26,1380"));
        wait_for_marker(&marker).await;
        tokio::fs::remove_file(&marker).await.unwrap();

        // Identical params with a running dnsmasq must early-return (no
        // rewrite, no SIGHUP reload).
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                Some(1380),
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(
            !marker.exists(),
            "an unchanged DHCP scope (including MTU) must not reload dnsmasq"
        );
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            initial,
            "an unchanged DHCP scope must not rewrite the config"
        );

        // MTU-only delta: same range/CIDR, different option 26. The old
        // range-line-only check would early-return; full config comparison
        // must rewrite and reload.
        store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                Some(1400),
            )
            .await
            .unwrap();
        let changed = tokio::fs::read_to_string(&conf).await.unwrap();
        assert!(
            changed.lines().any(|line| line == "dhcp-option=26,1400"),
            "MTU-only change must rewrite option 26: {changed}"
        );
        assert!(!changed.contains("dhcp-option=26,1380"), "{changed}");
        wait_for_marker(&marker).await;
        tokio::fs::remove_file(&marker).await.unwrap();

        // Removing the option (None) is also a delta that must rewrite and
        // reload.
        store
            .ensure_dhcp_scope(
                network_id,
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                &[],
                None,
            )
            .await
            .unwrap();
        let removed = tokio::fs::read_to_string(&conf).await.unwrap();
        assert!(
            !removed.contains("dhcp-option=26,"),
            "None must remove option 26: {removed}"
        );
        wait_for_marker(&marker).await;
    }
}
