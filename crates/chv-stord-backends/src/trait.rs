use async_trait::async_trait;
use chv_common::types::{BackendLocator, DevicePolicy};
use chv_common::AttachmentOwnership;
use chv_errors::ChvError;

/// Block size used for dirty-bitmap tracking: one bit per block.
///
/// Must match the block size the migration sender uses (its
/// `DEFAULT_BLOCK_SIZE`) so that bitmap bits map 1:1 to migration chunks.
pub const DIRTY_TRACKING_BLOCK_SIZE: u64 = 4 * 1024 * 1024; // 4 MiB

/// Maximum volume size accepted for dirty-bitmap tracking (16 TiB).
///
/// The bitmap stores one bit per [`DIRTY_TRACKING_BLOCK_SIZE`] block, so
/// capping the volume size bounds the bitmap allocation: 16 TiB needs at
/// most 512 KiB of bitmap. Larger volumes are rejected with
/// `InvalidArgument` instead of allocating an unbounded bitmap.
pub const MAX_DIRTY_TRACKING_VOLUME_SIZE_BYTES: u64 = 16 * 1024 * 1024 * 1024 * 1024;

/// Validate a block-write range against the volume size.
///
/// Returns the exclusive end offset (`offset + data_len`) on success. The
/// dirty bitmap is sized from the volume size, so `write_block`
/// implementations use this check to guarantee that a bitmap update can
/// never run past the end of the bitmap.
pub(crate) fn validate_write_bounds(
    offset: u64,
    data_len: u64,
    volume_size: u64,
) -> Result<u64, ChvError> {
    let end = offset
        .checked_add(data_len)
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "offset".to_string(),
            reason: format!(
                "write range offset {} + length {} overflows u64",
                offset, data_len
            ),
        })?;
    if end > volume_size {
        return Err(ChvError::InvalidArgument {
            field: "write_block".to_string(),
            reason: format!(
                "write range {}..{} exceeds volume size {} bytes",
                offset, end, volume_size
            ),
        });
    }
    Ok(end)
}

#[derive(Debug, Clone)]
pub struct VolumeExport {
    pub export_kind: String,
    pub export_path: String,
    pub attachment_handle: String,
}

/// Whether a backend can provide a write canary for a volume's backing
/// store (issue #394, Option A).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteCanaryCapability {
    /// Regular-file backing: every `write(2)` through *any* file
    /// descriptor — including the hypervisor's — updates the file's
    /// mtime/ctime, so a stat fingerprint is a reliable tripwire for
    /// *whether* the source was written. It deliberately does not claim
    /// *where*; that remains the #392 finalize digest's job.
    FileStat,
    /// Device- or object-backed store: data writes do not update the
    /// backing node's timestamps (block devices) or there is no local
    /// path to stat at all (RADOS objects). The sender proceeds without
    /// early detection and the #392 finalize digest remains the
    /// (late) correctness gate.
    Unavailable { reason: String },
}

/// Result of observing one named snapshot artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotObservation {
    pub exists: bool,
    /// Present iff `exists`, and must change if the artifact is replaced.
    pub identity: Option<String>,
}

/// A stat fingerprint of a volume's backing store, sampled by the
/// migration sender as its write canary (issue #394, Option A).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteCanaryFingerprint {
    pub capability: WriteCanaryCapability,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    pub ctime_sec: i64,
    pub ctime_nsec: i64,
    pub size: u64,
}

impl WriteCanaryFingerprint {
    /// Whether the stat-observable parts of two fingerprints match.
    ///
    /// The capability is deliberately excluded: two probes of the same
    /// volume through the same backend report the same capability by
    /// construction, and the sender's tripwire is the (mtime, ctime,
    /// size) triple. `atime` is deliberately not sampled — the sender's
    /// own `read_block` reads would trip a canary that included it.
    pub fn stat_matches(&self, other: &WriteCanaryFingerprint) -> bool {
        self.mtime_sec == other.mtime_sec
            && self.mtime_nsec == other.mtime_nsec
            && self.ctime_sec == other.ctime_sec
            && self.ctime_nsec == other.ctime_nsec
            && self.size == other.size
    }
}

#[derive(Debug, Clone)]
pub struct BackendHealth {
    pub status: String,
    pub backend_state: String,
    pub last_error: String,
}

/// #990: the read-only facts an operator clone-target reclaim needs before
/// it may free a target id.
///
/// `exists` is a published artifact at the carrier locator. `part_in_flight`
/// is a sibling `.{dest}.{pid}.part` copy temp — stord publishes clones via
/// that temp plus rename, so a live temp means a publisher may still be
/// copying. `size_bytes` is the published artifact's size (0 when absent).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArtifactStat {
    pub exists: bool,
    pub part_in_flight: bool,
    pub size_bytes: u64,
}

#[async_trait]
pub trait StorageBackend: Send + Sync + 'static {
    async fn open(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        policy: &DevicePolicy,
    ) -> Result<VolumeExport, ChvError>;

    async fn close(&self, volume_id: &str, handle: &str) -> Result<(), ChvError>;

    async fn attach(
        &self,
        volume_id: &str,
        handle: &str,
        vm_id: &str,
    ) -> Result<VolumeExport, ChvError>;

    async fn detach(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: AttachmentOwnership,
        force: bool,
    ) -> Result<(), ChvError>;

    async fn health(&self, volume_id: &str, handle: &str) -> Result<BackendHealth, ChvError>;

    /// #990: read-only stat of a volume's carrier artifact and any in-flight
    /// `.{dest}.{pid}.part` publish temp in the same directory.
    ///
    /// The operator reclaim uses this to prove no artifact may exist at the
    /// target id before it frees the row. The probe **never creates,
    /// truncates, renames, or deletes** anything — it only stats the carrier
    /// and scans its directory. `exists=false` is a successful observation;
    /// a backend that cannot answer returns a typed refusal, never a
    /// fabricated absent result. The default is that typed refusal, so only a
    /// backend with local/carrier filesystem semantics opts in.
    async fn stat_artifact(
        &self,
        _volume_id: &str,
        _locator: &BackendLocator,
    ) -> Result<ArtifactStat, ChvError> {
        Err(ChvError::InvalidArgument {
            field: "backend_class".to_string(),
            reason: format!(
                "read-only artifact stat is not supported by the {} backend",
                self.backend_id()
            ),
        })
    }

    /// #990: whether this backend can stat artifacts for a wire backend
    /// class. The stat RPC carries only the class (not the open session), so
    /// the handler must refuse a class this backend does not serve instead of
    /// interpreting its locator as a local path.
    fn supports_artifact_stat(&self, _backend_class: &str) -> bool {
        false
    }

    /// #983: the backend's freshest recorded degraded-health observation for
    /// a volume, if any.
    ///
    /// `GetVolumeHealth` consults this **only** when the volume has no live
    /// session; a live session's own [`StorageBackend::health`] probe still
    /// wins. The default is `None`: only file-backed classes emit the
    /// storage-profile contract's capacity observation, and a backend that
    /// does not record one keeps the session-only `unknown` fallback.
    async fn degraded_health(&self, _volume_id: &str) -> Option<BackendHealth> {
        None
    }

    async fn resize(
        &self,
        volume_id: &str,
        handle: &str,
        new_size_bytes: u64,
    ) -> Result<(), ChvError>;

    /// Row 16: operation-scoped, session-free resize of a detached volume at
    /// an explicit canonical backend locator.
    ///
    /// The qualified Core path is local raw only. Implementations MUST
    /// validate class/locator/options/format, verify the existing artifact
    /// has exactly `expected_old_size_bytes` before mutating (no-follow open
    /// for local), reject shrink/equal sizes, grow only to
    /// `new_size_bytes`, sync the data/metadata before returning success, and
    /// never invent a session or handle. The default is a typed capability
    /// refusal so a backend without a safe detached path cannot be mistaken
    /// for success.
    async fn resize_at_locator(
        &self,
        volume_id: &str,
        _locator: &BackendLocator,
        _expected_old_size_bytes: u64,
        _new_size_bytes: u64,
    ) -> Result<(), ChvError> {
        Err(ChvError::InvalidArgument {
            field: "backend_class".to_string(),
            reason: format!(
                "detached locator-based resize is not supported by the {} backend for volume {}",
                self.backend_id(),
                volume_id
            ),
        })
    }

    /// Whether this backend supports detached locator-based resize for the
    /// wire backend class. The handler refuses non-qualified classes before
    /// any durable claim or artifact mutation.
    fn supports_locator_resize(&self, _backend_class: &str) -> bool {
        false
    }

    async fn prepare_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: AttachmentOwnership,
        snapshot_name: &str,
    ) -> Result<(), ChvError>;

    /// #967: whether this backend keeps a canonical local carrier
    /// `{volume_id}.img` under stord's runtime dir even when no session is
    /// open.
    ///
    /// A standalone volume that was created but never attached has no
    /// session row, yet the executor contract says detached volumes may be
    /// snapshotted. Only a backend that answers `true` can resolve such a
    /// volume from its carrier; the default is `false` so the generic handler
    /// never fabricates a backend-specific handle for classes it does not
    /// serve (LVM/Ceph/iSCSI locators are device identifiers, not files).
    fn serves_detached_local_carrier(&self) -> bool {
        false
    }

    /// #1003: the backend's own identifier, for refusals raised before a
    /// volume's storage class is known.
    ///
    /// `restore_snapshot`/`delete_snapshot` (and the other sessionless
    /// snapshot verbs) carry only a volume id: with no session and no
    /// detached local carrier, the refusal must still name *something*
    /// honest. Naming the selected backend is truthful — it is the component
    /// that declined — while inventing a storage class would not be. The
    /// default is the legacy stord label; concrete backends override it.
    fn backend_id(&self) -> &'static str {
        "stord"
    }

    /// #946: record the storage class a volume was last served under, so
    /// copy-time diagnostics can name the class after a restart. Default
    /// no-op: only file-backed classes keep a class registry.
    async fn note_volume_class(&self, _volume_id: &str, _class: &str) {}

    /// #1003: the storage class the backend last served a volume under, when
    /// it still knows one.
    ///
    /// A sessionless snapshot-family verb carries only a volume id. One
    /// backend can serve several classes — the local file backend serves both
    /// `local` and `nfs` — so the handler asks for the recorded class to
    /// answer honestly: a known non-`local` class is a capability refusal
    /// naming that class, while `local` or an unknown class keeps the
    /// carrier-miss `NotFound`. The default is `None`: backends without a
    /// class registry keep their selected-backend label.
    async fn volume_class_hint(&self, _volume_id: &str) -> Option<String> {
        None
    }

    async fn prepare_clone(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: AttachmentOwnership,
        clone_name: &str,
    ) -> Result<(), ChvError>;

    async fn restore_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<(), ChvError>;

    /// Whether this backend implements [`Self::restore_snapshot_verified`].
    ///
    /// The Core restore handler checks this before writing a pending durable
    /// claim, so a backend that only inherits the default refusal can never
    /// strand unresolved pending crash evidence. The default is `false`.
    fn supports_verified_snapshot_restore(&self) -> bool {
        false
    }

    /// Verify the snapshot artifact's per-creation identity immediately before
    /// restoring it, then atomically publish the restored volume carrier.
    ///
    /// Implementations MUST open the canonical snapshot without following a
    /// final-component symlink, prove it is a regular file, and confirm its
    /// identity equals `expected_identity` (missing/empty/changed fails closed
    /// without touching the volume). The copy must be cancellation-safe and
    /// publish via a temp file and atomic rename, leaving the live volume
    /// unchanged on any failure or cancellation. The default refuses because a
    /// name-only restore cannot honor a Core durable identity claim.
    async fn restore_snapshot_verified(
        &self,
        volume_id: &str,
        _handle: &str,
        _snapshot_name: &str,
        _expected_identity: &str,
    ) -> Result<(), ChvError> {
        Err(ChvError::SnapshotUnsupportedBackend {
            volume_id: volume_id.to_string(),
            backend: self.backend_id().to_string(),
            reason: "this backend cannot verify snapshot identity before restore".to_string(),
        })
    }

    async fn delete_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<(), ChvError>;

    /// Read-only existence proof for one named snapshot artifact.
    ///
    /// `Ok(true)` means exactly one usable artifact exists, `Ok(false)` means
    /// it is absent, and an error means the observation itself was unsafe or
    /// unsupported. The default is a typed capability refusal so a backend
    /// that cannot prove existence can never turn a Core-managed delete into
    /// a silent success. Backends that implement this must not mutate the
    /// artifact or its carrier.
    async fn stat_snapshot(
        &self,
        volume_id: &str,
        _handle: &str,
        _snapshot_name: &str,
    ) -> Result<bool, ChvError> {
        Err(ChvError::SnapshotUnsupportedBackend {
            volume_id: volume_id.to_string(),
            backend: self.backend_id().to_string(),
            reason: "this backend cannot prove snapshot existence".to_string(),
        })
    }

    /// Read-only existence proof plus an immutable artifact identity for one
    /// named snapshot.
    ///
    /// `exists == false` must carry no identity. `exists == true` must carry
    /// an identity string that changes if the artifact is replaced or
    /// recreated at the same name. Core-managed deletion records this identity
    /// in its durable pending claim and refuses to replay the destructive
    /// unlink if the current artifact no longer matches it. The default is a
    /// typed capability refusal so a backend that cannot prove identity never
    /// licenses a name-only delete.
    async fn observe_snapshot(
        &self,
        volume_id: &str,
        _handle: &str,
        _snapshot_name: &str,
    ) -> Result<SnapshotObservation, ChvError> {
        Err(ChvError::SnapshotUnsupportedBackend {
            volume_id: volume_id.to_string(),
            backend: self.backend_id().to_string(),
            reason: "this backend cannot prove snapshot artifact identity".to_string(),
        })
    }

    /// Verify the artifact identity immediately before unlinking the named
    /// snapshot, then remove it. A missing, replaced, or ambiguous artifact
    /// fails closed without deleting anything. The default refuses because a
    /// name-only delete cannot honor a Core durable identity claim.
    async fn delete_snapshot_verified(
        &self,
        volume_id: &str,
        _handle: &str,
        _snapshot_name: &str,
        _expected_identity: &str,
    ) -> Result<(), ChvError> {
        Err(ChvError::SnapshotUnsupportedBackend {
            volume_id: volume_id.to_string(),
            backend: self.backend_id().to_string(),
            reason: "this backend cannot verify snapshot identity before delete".to_string(),
        })
    }

    /// Remove any verified quarantine orphan left by an interrupted delete of
    /// `volume_id`/`snapshot_name` whose per-creation identity matches
    /// `expected_identity`. Core pending-replay calls this after observing the
    /// canonical artifact missing so a crash between quarantine rename and
    /// unlink does not retain snapshot bytes forever. Default no-op for
    /// backends that do not use quarantine.
    async fn cleanup_snapshot_quarantine(
        &self,
        _volume_id: &str,
        _handle: &str,
        _snapshot_name: &str,
        _expected_identity: &str,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    /// Row 1: provision a brand-new standalone volume carrier without
    /// opening a stord session or acquiring any lease.
    ///
    /// The qualified Core-managed create path is local-only. Implementations
    /// MUST:
    /// - refuse with a typed error when the class/format/options are not
    ///   qualified (non-local classes, NFS option fields, declared qcow2);
    /// - refuse to overwrite, truncate, or reuse an existing path/artifact
    ///   (use no-overwrite creation);
    /// - materialize exactly `size_bytes`, sync the carrier data and its
    ///   parent directory entry before returning success, and leave no
    ///   session/lease behind;
    /// - remove/refuse any carrier created by a failed attempt so a pending
    ///   claim recovery cannot mistake a failed durability barrier for success;
    /// - fail closed on unsafe ids, paths, symlinks, or non-regular carriers.
    ///
    /// The default is a typed capability refusal so a backend that cannot
    /// safely provision can never be mistaken for a successful create.
    async fn provision(
        &self,
        volume_id: &str,
        _locator: &BackendLocator,
        _size_bytes: u64,
    ) -> Result<VolumeExport, ChvError> {
        Err(ChvError::InvalidArgument {
            field: "backend_class".to_string(),
            reason: format!(
                "volume provisioning is not supported by the {} backend for volume {}",
                self.backend_id(),
                volume_id
            ),
        })
    }

    /// Whether this backend can provision a standalone carrier for the wire
    /// backend class. The handler refuses non-qualified classes before any
    /// durable claim or artifact side effect.
    fn supports_provision(&self, _backend_class: &str) -> bool {
        false
    }

    /// #522 (DP3): physically destroy a volume's backing store.
    ///
    /// The first data-destroying primitive in the backend trait — the
    /// reclaim half of the volume-delete design. Two contract rules:
    ///
    /// - **Idempotent by contract:** destroying a volume whose backing
    ///   store is already gone is `Ok(())`, never an error. Crash-redrive,
    ///   operator retry, and a create dispatch that never landed must all
    ///   be able to replay a delete without manufacturing a failure on
    ///   the absent artifact (PR 2's accept-time story depends on it).
    /// - **Locator discipline (DP4):** the `locator` is the CREATE
    ///   carrier's (`{volume_id}.img` relative for local, the
    ///   `/dev/mapper/{vg}-{vid}` dm-path token for LVM) — the destroy
    ///   must target exactly what create provisioned. The attach path's
    ///   stray bare-id file is deliberately NOT chased (#533).
    ///
    /// Per-backend semantics: local unlinks if present (absent = Ok);
    /// LVM runs `lvremove -y` if the LV exists (absent = Ok); iscsi and
    /// ceph refuse loudly with `InvalidArgument` — those classes are
    /// unqualified even at open (#379 §8), so a destroy that silently
    /// no-opped would tombstone the row and reclaim nothing (the exact
    /// silent-leak failure class this primitive exists to kill).
    ///
    /// Sessions are the stord handler's guard, not the backend's: the
    /// caller (stord's `destroy_volume` handler) refuses while an open
    /// session exists for the volume.
    async fn destroy(&self, volume_id: &str, locator: &BackendLocator) -> Result<(), ChvError>;

    async fn set_device_policy(
        &self,
        volume_id: &str,
        handle: &str,
        policy: &DevicePolicy,
    ) -> Result<(), ChvError>;

    // --- Phase 2.1-2.2: Migration methods ---

    async fn read_block(
        &self,
        volume_id: &str,
        handle: &str,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, ChvError>;

    async fn write_block(
        &self,
        volume_id: &str,
        handle: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<(), ChvError>;

    /// Flush a volume's backing store to stable storage: `File::sync_all()`
    /// followed by `fsync` on the parent directory (E08, D-E08-4).
    ///
    /// [`Self::write_block`] is deliberately unchanged. It is the migration
    /// hot path, and an fsync per 4 MiB block would be catastrophic for
    /// throughput. The offline E08 copy instead runs its bounded chunk loop
    /// once and calls this method **once**, after the last chunk and before
    /// computing the destination digest, so the digest cannot be read from
    /// page cache and a power loss cannot truncate an apparently "verified"
    /// volume. The file-backed local/nfs backend implements it; the
    /// device/object backends refuse loudly, exactly like their other
    /// unqualified primitives.
    async fn sync_volume(&self, volume_id: &str, handle: &str) -> Result<(), ChvError>;

    /// Re-prove that a class `nfs` locator's mount is still the expected NFS
    /// export (`fstype` + `fsid`). Non-`nfs` classes return `Ok(())`.
    ///
    /// E08: the offline copy writes, fsyncs, digests, and renames through the
    /// mount, so it re-runs the fence at each of those points. Control-plane
    /// preflight cannot close the window — it runs before the write and the
    /// export can be unmounted or replaced afterwards.
    async fn verify_export(&self, locator: &BackendLocator) -> Result<(), ChvError>;

    async fn volume_size(&self, volume_id: &str, handle: &str) -> Result<u64, ChvError>;

    async fn create_receiving_volume(
        &self,
        volume_id: &str,
        size_bytes: u64,
        format: &str,
    ) -> Result<VolumeExport, ChvError>;

    /// Initialize dirty-bitmap tracking for a volume that has been opened.
    ///
    /// The bitmap is sized from `volume_size_bytes` with one bit per
    /// [`DIRTY_TRACKING_BLOCK_SIZE`] block and starts all-clear. chv-stord
    /// calls this when a volume session is opened so that migration
    /// dirty-sync rounds can always snapshot a bitmap for an open volume
    /// (an empty one when nothing was written yet).
    ///
    /// **What this bitmap is — and is not (#394, R1).** It is stord-private
    /// userspace state, marked exclusively by this crate's `write_block`.
    /// The write interception the original migration plan envisioned
    /// (io_uring / handle wrapping, plan §2.2) was never implemented, so
    /// the bitmap **cannot observe guest or host writes** that bypass
    /// stord — which on a *source* volume is every write that matters
    /// (in production, nothing calls `write_block` on a source volume
    /// during migration; the only product caller is the migration
    /// *receiver*, on the destination). The dirty-sync rounds are
    /// protocol machinery for stord-visible writes, not live-migration
    /// support; concurrent-write migration is rejected early by the
    /// sender's write canary (`write_canary_probe`) and fail-closed by
    /// the #392 finalize digest.
    ///
    /// The default implementation is a no-op: backends without dirty
    /// tracking accept the call and simply don't track writes.
    async fn enable_dirty_tracking(
        &self,
        _volume_id: &str,
        _handle: &str,
        _volume_size_bytes: u64,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    /// Atomically snapshot the dirty bitmap and clear it.
    ///
    /// Acquires a write lock, clones the bitmap, resets it to zeros, and returns
    /// the snapshot. This prevents any window where dirty writes could be lost
    /// between a separate get + clear sequence.
    ///
    /// The default implementation returns `NotFound`: backends that support
    /// dirty tracking must override it.
    async fn snapshot_and_clear_dirty_bitmap(
        &self,
        _volume_id: &str,
        handle: &str,
    ) -> Result<Vec<u8>, ChvError> {
        Err(ChvError::NotFound {
            resource: "dirty_tracker".to_string(),
            id: handle.to_string(),
        })
    }

    /// Probe a volume's backing store for the migration write canary
    /// (issue #394, Option A).
    ///
    /// The migration sender samples a fingerprint immediately before
    /// bulk copy and re-checks it at every dirty-round boundary and at
    /// the pre-pause gate. On a backend with
    /// [`WriteCanaryCapability::FileStat`], any stat change means the
    /// source was written during the migration — writes the dirty
    /// bitmap provably cannot account for — and the sender fails the
    /// migration *early* with `source_modified_during_migration`
    /// (VM never paused) instead of wasting a full transfer and failing
    /// late at the #392 finalize digest.
    ///
    /// The default implementation reports
    /// [`WriteCanaryCapability::Unavailable`]: backends whose backing
    /// store cannot be stat-observed (block devices, RADOS objects) opt
    /// out, and the sender falls back to finalize-digest verification
    /// only (the pre-#394 behavior).
    async fn write_canary_probe(
        &self,
        _volume_id: &str,
        _handle: &str,
    ) -> Result<WriteCanaryFingerprint, ChvError> {
        Ok(WriteCanaryFingerprint {
            capability: WriteCanaryCapability::Unavailable {
                reason: "backend does not expose a write-observable backing file".to_string(),
            },
            mtime_sec: 0,
            mtime_nsec: 0,
            ctime_sec: 0,
            ctime_nsec: 0,
            size: 0,
        })
    }
}

/// Blanket implementation allowing `Box<dyn StorageBackend>` to be used as a
/// `StorageBackend`. This enables runtime backend selection in chv-stord.
#[async_trait]
impl StorageBackend for Box<dyn StorageBackend> {
    async fn open(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        policy: &DevicePolicy,
    ) -> Result<VolumeExport, ChvError> {
        (**self).open(volume_id, locator, policy).await
    }

    async fn close(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
        (**self).close(volume_id, handle).await
    }

    async fn attach(
        &self,
        volume_id: &str,
        handle: &str,
        vm_id: &str,
    ) -> Result<VolumeExport, ChvError> {
        (**self).attach(volume_id, handle, vm_id).await
    }

    async fn detach(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: AttachmentOwnership,
        force: bool,
    ) -> Result<(), ChvError> {
        (**self).detach(volume_id, handle, ownership, force).await
    }

    async fn health(&self, volume_id: &str, handle: &str) -> Result<BackendHealth, ChvError> {
        (**self).health(volume_id, handle).await
    }

    async fn degraded_health(&self, volume_id: &str) -> Option<BackendHealth> {
        (**self).degraded_health(volume_id).await
    }

    async fn resize(
        &self,
        volume_id: &str,
        handle: &str,
        new_size_bytes: u64,
    ) -> Result<(), ChvError> {
        (**self).resize(volume_id, handle, new_size_bytes).await
    }

    async fn resize_at_locator(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        expected_old_size_bytes: u64,
        new_size_bytes: u64,
    ) -> Result<(), ChvError> {
        (**self)
            .resize_at_locator(volume_id, locator, expected_old_size_bytes, new_size_bytes)
            .await
    }

    fn supports_locator_resize(&self, backend_class: &str) -> bool {
        (**self).supports_locator_resize(backend_class)
    }

    async fn prepare_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: AttachmentOwnership,
        snapshot_name: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .prepare_snapshot(volume_id, handle, ownership, snapshot_name)
            .await
    }

    async fn prepare_clone(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: AttachmentOwnership,
        clone_name: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .prepare_clone(volume_id, handle, ownership, clone_name)
            .await
    }

    async fn restore_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .restore_snapshot(volume_id, handle, snapshot_name)
            .await
    }

    fn supports_verified_snapshot_restore(&self) -> bool {
        (**self).supports_verified_snapshot_restore()
    }

    async fn restore_snapshot_verified(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
        expected_identity: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .restore_snapshot_verified(volume_id, handle, snapshot_name, expected_identity)
            .await
    }

    async fn delete_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .delete_snapshot(volume_id, handle, snapshot_name)
            .await
    }

    async fn stat_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<bool, ChvError> {
        (**self)
            .stat_snapshot(volume_id, handle, snapshot_name)
            .await
    }

    async fn observe_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<SnapshotObservation, ChvError> {
        (**self)
            .observe_snapshot(volume_id, handle, snapshot_name)
            .await
    }

    async fn delete_snapshot_verified(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
        expected_identity: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .delete_snapshot_verified(volume_id, handle, snapshot_name, expected_identity)
            .await
    }

    async fn cleanup_snapshot_quarantine(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
        expected_identity: &str,
    ) -> Result<(), ChvError> {
        (**self)
            .cleanup_snapshot_quarantine(volume_id, handle, snapshot_name, expected_identity)
            .await
    }

    async fn provision(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        size_bytes: u64,
    ) -> Result<VolumeExport, ChvError> {
        (**self).provision(volume_id, locator, size_bytes).await
    }

    fn supports_provision(&self, backend_class: &str) -> bool {
        (**self).supports_provision(backend_class)
    }

    async fn destroy(&self, volume_id: &str, locator: &BackendLocator) -> Result<(), ChvError> {
        (**self).destroy(volume_id, locator).await
    }

    async fn set_device_policy(
        &self,
        volume_id: &str,
        handle: &str,
        policy: &DevicePolicy,
    ) -> Result<(), ChvError> {
        (**self).set_device_policy(volume_id, handle, policy).await
    }

    async fn read_block(
        &self,
        volume_id: &str,
        handle: &str,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, ChvError> {
        (**self).read_block(volume_id, handle, offset, length).await
    }

    async fn write_block(
        &self,
        volume_id: &str,
        handle: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<(), ChvError> {
        (**self).write_block(volume_id, handle, offset, data).await
    }

    async fn sync_volume(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
        (**self).sync_volume(volume_id, handle).await
    }

    async fn verify_export(&self, locator: &BackendLocator) -> Result<(), ChvError> {
        (**self).verify_export(locator).await
    }

    async fn volume_size(&self, volume_id: &str, handle: &str) -> Result<u64, ChvError> {
        (**self).volume_size(volume_id, handle).await
    }

    async fn create_receiving_volume(
        &self,
        volume_id: &str,
        size_bytes: u64,
        format: &str,
    ) -> Result<VolumeExport, ChvError> {
        (**self)
            .create_receiving_volume(volume_id, size_bytes, format)
            .await
    }

    async fn enable_dirty_tracking(
        &self,
        volume_id: &str,
        handle: &str,
        volume_size_bytes: u64,
    ) -> Result<(), ChvError> {
        (**self)
            .enable_dirty_tracking(volume_id, handle, volume_size_bytes)
            .await
    }

    async fn snapshot_and_clear_dirty_bitmap(
        &self,
        volume_id: &str,
        handle: &str,
    ) -> Result<Vec<u8>, ChvError> {
        (**self)
            .snapshot_and_clear_dirty_bitmap(volume_id, handle)
            .await
    }

    async fn write_canary_probe(
        &self,
        volume_id: &str,
        handle: &str,
    ) -> Result<WriteCanaryFingerprint, ChvError> {
        (**self).write_canary_probe(volume_id, handle).await
    }

    async fn stat_artifact(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
    ) -> Result<ArtifactStat, ChvError> {
        // #1014: same forwarding rule as below. `chv-stord` erases the
        // selected backend to `Box<dyn StorageBackend>`; without this the
        // boxed impl falls back to the trait default and every local-class
        // artifact probe is refused as unsupported.
        (**self).stat_artifact(volume_id, locator).await
    }

    fn supports_artifact_stat(&self, backend_class: &str) -> bool {
        // #1014: `stat_artifact` alone is not enough — the handler asks this
        // before dispatching, so a missing forward turns a clean absence into
        // a typed capability refusal in the production shape.
        (**self).supports_artifact_stat(backend_class)
    }

    fn serves_detached_local_carrier(&self) -> bool {
        // #967: must be forwarded. Production erases the selected backend to
        // `Box<dyn StorageBackend>` in `chv-stord`, so a default `false` here
        // would silently disable the detached-carrier fallback in the field
        // while direct-construction tests kept passing.
        (**self).serves_detached_local_carrier()
    }

    fn backend_id(&self) -> &'static str {
        // #1003: same forwarding rule as `serves_detached_local_carrier` —
        // production erases the backend to `Box<dyn StorageBackend>`, and a
        // default label here would make every sessionless refusal name
        // "stord" instead of the backend that declined.
        (**self).backend_id()
    }

    async fn note_volume_class(&self, volume_id: &str, class: &str) {
        // #946: same forwarding rule as above — the boxed production shape
        // must repopulate the class registry on startup hydration.
        (**self).note_volume_class(volume_id, class).await
    }

    async fn volume_class_hint(&self, volume_id: &str) -> Option<String> {
        // #1003: same forwarding rule — a default `None` here would hide the
        // recorded class in production and turn a typed class refusal back
        // into a carrier-miss `NotFound`.
        (**self).volume_class_hint(volume_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_write_bounds_accepts_in_range_writes() {
        // A write ending exactly at the volume size is in range.
        assert_eq!(validate_write_bounds(3, 7, 10).unwrap(), 10);
        assert_eq!(validate_write_bounds(0, 0, 0).unwrap(), 0);
        assert_eq!(validate_write_bounds(0, 0, 4096).unwrap(), 0);
    }

    #[test]
    fn validate_write_bounds_rejects_out_of_range_writes() {
        assert!(matches!(
            validate_write_bounds(0, 100, 99),
            Err(ChvError::InvalidArgument { .. })
        ));
        assert!(matches!(
            validate_write_bounds(50, 51, 100),
            Err(ChvError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn validate_write_bounds_rejects_offset_overflow() {
        assert!(matches!(
            validate_write_bounds(u64::MAX, 1, u64::MAX),
            Err(ChvError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn boxed_backend_forwards_verified_snapshot_restore_capability() {
        // Production erases the selected backend to `Box<dyn StorageBackend>`;
        // without forwarding, Core restore would always be refused as
        // unsupported in the field while direct-construction tests passed.
        let local: Box<dyn StorageBackend> = Box::new(crate::local::LocalFileBackend::new(
            std::path::PathBuf::from("/tmp/unused-stord-runtime"),
        ));
        assert!(local.supports_verified_snapshot_restore());
    }
}
