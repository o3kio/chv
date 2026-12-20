#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Restart-recovery coverage for issue #1057.
//!
//! The source-side mid-transfer kill/restart path lives in
//! `migration_e2e.rs` (it drives the real `StorageServiceImpl` sender and the
//! real mTLS destination). This file pins the destination half and the
//! journal/startup edge cases:
//!
//! - killing a destination stord runtime mid-receive leaves the durable
//!   `Receiving` record + partial file; restart recovery destroys the partial
//!   file and clears the record idempotently,
//! - pre-existing and verified-finalized destination volumes are never
//!   destroyed by recovery,
//! - in-doubt or unsupported cleanup fails closed loudly and keeps the record,
//! - corrupt journal state fails startup loudly instead of silently dropping
//!   recovery ownership.

use chv_common::migration_auth::MigrationTokenCodec;
use chv_stord_api::chv_stord_api::{
    migration_message, storage_migration_service_client::StorageMigrationServiceClient,
    storage_migration_service_server::StorageMigrationServiceServer, AckStatus, BlockChunk,
    FinalizeComplete, InitMigration, MigrationMessage,
};
use chv_stord_backends::LocalFileBackend;
use chv_stord_core::handlers::StorageServiceImpl;
use chv_stord_core::migration::auth::{MigrationLimits, MigrationReceiverAuthorization};
use chv_stord_core::migration::journal::{
    DestinationPhase, DestinationRecord, JournalRecord, MigrationJournal,
    MIGRATION_JOURNAL_SCHEMA_VERSION,
};
use chv_stord_core::migration::service::StorageMigrationServiceImpl;
use chv_stord_core::session::SessionTable;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::transport::{Channel, Endpoint, Server};

const BLOCK: u64 = 4 * 1024 * 1024;
const MIGRATION_SIGNING_SECRET: &[u8] = b"restart-recovery-signing-secret-0123456789abcdef";
const SOURCE_NODE_ID: &str = "stord-source";
const DESTINATION_NODE_ID: &str = "stord-destination";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

fn required_auth() -> MigrationReceiverAuthorization {
    MigrationReceiverAuthorization::required(MIGRATION_SIGNING_SECRET, DESTINATION_NODE_ID)
        .expect("test authorization must construct")
}

fn token(volume_id: &str, size_bytes: u64) -> String {
    MigrationTokenCodec::new(MIGRATION_SIGNING_SECRET)
        .expect("test signing secret is long enough")
        .mint(
            SOURCE_NODE_ID,
            DESTINATION_NODE_ID,
            volume_id,
            size_bytes,
            Duration::from_secs(300),
        )
        .expect("token mint must succeed")
}

fn init(volume_id: &str, size_bytes: u64, authorization: String) -> MigrationMessage {
    MigrationMessage {
        payload: Some(migration_message::Payload::Init(InitMigration {
            volume_id: volume_id.to_string(),
            size_bytes,
            block_size: BLOCK as u32,
            format: "raw".to_string(),
            checksum_type: "crc32".to_string(),
            authorization,
        })),
    }
}

async fn client(addr: SocketAddr) -> StorageMigrationServiceClient<Channel> {
    let channel = Endpoint::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect_timeout(REQUEST_TIMEOUT)
        .connect()
        .await
        .expect("in-process client must connect");
    StorageMigrationServiceClient::new(channel)
}

async fn expect_ready(inbound: &mut tonic::Streaming<MigrationMessage>, volume_id: &str) {
    let ready = tokio::time::timeout(REQUEST_TIMEOUT, inbound.message())
        .await
        .expect("receiver must send MigrationReady promptly")
        .expect("stream must stay healthy")
        .expect("expected MigrationReady, got end of stream");
    match ready.payload {
        Some(migration_message::Payload::Ready(ready)) => {
            assert_eq!(ready.dest_volume_id, volume_id)
        }
        other => panic!("expected MigrationReady, got {other:?}"),
    }
}

fn destination_record(volume_id: &str, phase: DestinationPhase) -> DestinationRecord {
    DestinationRecord {
        schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
        generation: 1,
        volume_id: volume_id.to_string(),
        peer: SOURCE_NODE_ID.to_string(),
        size_bytes: BLOCK,
        format: "raw".to_string(),
        phase,
        handle: format!("local-{volume_id}-{volume_id}.img"),
        backend_id: "local".to_string(),
        backend_class: "local".to_string(),
        locator: format!("{volume_id}.img"),
        preexisting_artifact: Some(false),
        error_message: String::new(),
        updated_at_unix_ms: 123,
    }
}

/// Killing the destination runtime mid-receive leaves the durable Receiving
/// record and the partial file; restarting the destination stord must remove
/// the stord-owned partial volume and clear the record idempotently.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn destination_kill_mid_receive_is_cleaned_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let dest_path = dir.path().join("vol-dest-restart.img");
    let journal = MigrationJournal::for_runtime_dir(dir.path());

    let dest_dir = dir.path().to_path_buf();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<SocketAddr>();
    let (kill_tx, kill_rx) = tokio::sync::oneshot::channel::<()>();

    let dest_thread = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("destination runtime build failed: {e}"))?;
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| format!("bind failed: {e}"))?;
            let addr = listener
                .local_addr()
                .map_err(|e| format!("addr failed: {e}"))?;
            let backend = Arc::new(LocalFileBackend::new(dest_dir.clone()));
            let service = StorageMigrationServiceImpl::new(
                backend,
                dest_dir,
                required_auth(),
                MigrationLimits::default(),
            );
            ready_tx.send(addr).unwrap();
            let serve = Server::builder()
                .add_service(StorageMigrationServiceServer::new(service))
                .serve_with_incoming(TcpListenerStream::new(listener));
            tokio::select! {
                result = serve => {
                    return Err(format!("destination server exited unexpectedly: {result:?}"));
                }
                _ = kill_rx => {}
            }
            Ok(())
        })
    });

    let addr = tokio::task::spawn_blocking(move || ready_rx.recv().unwrap())
        .await
        .unwrap();
    let mut client = client(addr).await;
    let (tx, rx) = mpsc::channel(8);
    tx.send(init(
        "vol-dest-restart",
        BLOCK,
        token("vol-dest-restart", BLOCK),
    ))
    .await
    .unwrap();
    let mut inbound = client
        .stream_blocks(ReceiverStream::new(rx))
        .await
        .expect("destination must admit the stream")
        .into_inner();
    expect_ready(&mut inbound, "vol-dest-restart").await;

    assert!(
        dest_path.exists(),
        "destination must have created the receiving artifact"
    );
    let records = journal.load_all().await.unwrap();
    assert_eq!(records.len(), 1);
    match &records[0] {
        JournalRecord::Destination(record) => {
            assert_eq!(record.phase, DestinationPhase::Receiving);
            assert_eq!(record.peer, SOURCE_NODE_ID);
        }
        other => panic!("expected destination record, got {other:?}"),
    }

    // Kill the destination runtime without dropping the client stream first:
    // no graceful receiver cleanup or close runs.
    kill_tx.send(()).unwrap();
    dest_thread
        .await
        .expect("destination thread must not panic")
        .expect("destination thread must succeed");

    assert!(
        dest_path.exists(),
        "abrupt kill must leave the partial artifact for restart recovery"
    );
    let records = journal.load_all().await.unwrap();
    assert!(matches!(
        records.as_slice(),
        [JournalRecord::Destination(record)] if record.phase == DestinationPhase::Receiving
    ));

    // Restart destination stord on the same runtime_dir and recover.
    let restarted_backend = Arc::new(LocalFileBackend::new(dir.path().to_path_buf()));
    let restarted = StorageMigrationServiceImpl::new(
        restarted_backend,
        dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    assert_eq!(
        restarted.recover_destinations().await.unwrap(),
        1,
        "one Receiving destination record must be recovered"
    );
    assert!(
        !dest_path.exists(),
        "restart recovery must destroy the stord-owned partial destination volume"
    );
    assert!(
        journal.load_all().await.unwrap().is_empty(),
        "restart recovery must clear the destination journal record"
    );
    assert_eq!(
        restarted.recover_destinations().await.unwrap(),
        0,
        "recovery must be idempotent"
    );

    drop(tx);
    drop(inbound);
}

/// Recovery must never delete a pre-existing live volume or a destination
/// volume that already reached the verified `Finalized` commit point.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn destination_recovery_preserves_preexisting_and_finalized_volumes() {
    // A Preparing record that says the carrier pre-existed: clear the
    // record, leave the live volume byte-for-byte untouched.
    let pre_dir = tempfile::tempdir().unwrap();
    let pre_path = pre_dir.path().join("vol-live.img");
    std::fs::write(&pre_path, b"pre-existing live tenant data").unwrap();
    let pre_journal = MigrationJournal::for_runtime_dir(pre_dir.path());
    let mut record = destination_record("vol-live", DestinationPhase::Preparing);
    record.preexisting_artifact = Some(true);
    pre_journal.persist_destination(&record).await.unwrap();
    let pre_backend = Arc::new(LocalFileBackend::new(pre_dir.path().to_path_buf()));
    let pre_service = StorageMigrationServiceImpl::new(
        pre_backend,
        pre_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    assert_eq!(pre_service.recover_destinations().await.unwrap(), 1);
    assert_eq!(
        std::fs::read(&pre_path).unwrap(),
        b"pre-existing live tenant data",
        "recovery must not touch a pre-existing artifact"
    );
    assert!(pre_journal.load_all().await.unwrap().is_empty());

    // A Finalized record means the destination digest verified and the
    // volume was committed: keep the volume, retire the leftover record.
    let fin_dir = tempfile::tempdir().unwrap();
    let fin_path = fin_dir.path().join("vol-finalized.img");
    std::fs::write(&fin_path, b"verified committed data").unwrap();
    let fin_journal = MigrationJournal::for_runtime_dir(fin_dir.path());
    fin_journal
        .persist_destination(&destination_record(
            "vol-finalized",
            DestinationPhase::Finalized,
        ))
        .await
        .unwrap();
    let fin_backend = Arc::new(LocalFileBackend::new(fin_dir.path().to_path_buf()));
    let fin_service = StorageMigrationServiceImpl::new(
        fin_backend,
        fin_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    assert_eq!(fin_service.recover_destinations().await.unwrap(), 1);
    assert_eq!(
        std::fs::read(&fin_path).unwrap(),
        b"verified committed data",
        "recovery must keep a verified finalized destination volume"
    );
    assert!(fin_journal.load_all().await.unwrap().is_empty());

    // A Retained record marks an explicit integrity/protocol failure whose
    // partial volume is deliberately kept for operator inspection. Restart
    // recovery must preserve both the volume and the ownership record.
    let ret_dir = tempfile::tempdir().unwrap();
    let ret_path = ret_dir.path().join("vol-retained.img");
    std::fs::write(&ret_path, b"retained fail-closed evidence").unwrap();
    let ret_journal = MigrationJournal::for_runtime_dir(ret_dir.path());
    let mut retained = destination_record("vol-retained", DestinationPhase::Retained);
    retained.error_message = "CRC mismatch".to_string();
    ret_journal.persist_destination(&retained).await.unwrap();
    let ret_backend = Arc::new(LocalFileBackend::new(ret_dir.path().to_path_buf()));
    let ret_service = StorageMigrationServiceImpl::new(
        ret_backend,
        ret_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    assert_eq!(ret_service.recover_destinations().await.unwrap(), 0);
    assert_eq!(
        std::fs::read(&ret_path).unwrap(),
        b"retained fail-closed evidence",
        "recovery must keep an explicitly retained partial volume"
    );
    let ret_records = ret_journal.load_all().await.unwrap();
    assert!(matches!(
        ret_records.as_slice(),
        [JournalRecord::Destination(record)]
            if record.phase == DestinationPhase::Retained
                && record.error_message == "CRC mismatch"
    ));
    assert_eq!(ret_service.recover_destinations().await.unwrap(), 0);
}

/// Persisted local-class locators must be the exact canonical
/// `{volume_id}.img` under runtime_dir; absolute, `..`, unexpected, and
/// symlink-escaping locators fail closed before any backend destroy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn destination_recovery_rejects_unsafe_local_locators_before_destroy() {
    let root = tempfile::tempdir().unwrap();
    let runtime = root.path().join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    let outside = root.path().join("outside.img");
    std::fs::write(&outside, b"do not delete outside").unwrap();

    let journal = MigrationJournal::for_runtime_dir(&runtime);
    let backend = Arc::new(LocalFileBackend::new(runtime.clone()));
    let service = StorageMigrationServiceImpl::new(
        backend,
        runtime.clone(),
        required_auth(),
        MigrationLimits::default(),
    );

    for (volume_id, locator) in [
        ("vol-abs", outside.to_string_lossy().to_string()),
        ("vol-dotdot", "../outside.img".to_string()),
        ("vol-unexpected", "vol-unexpected.raw".to_string()),
    ] {
        let mut record = destination_record(volume_id, DestinationPhase::Receiving);
        record.locator = locator;
        journal.persist_destination(&record).await.unwrap();

        let err = service
            .recover_destinations()
            .await
            .expect_err("unsafe persisted local locator must fail closed");
        assert!(
            err.to_string()
                .contains("refused unsafe local destination locator"),
            "locator refusal must be explained: {err}"
        );
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            b"do not delete outside",
            "unsafe locator must never reach backend.destroy"
        );
        let records = journal.load_all().await.unwrap();
        assert!(
            records.iter().any(|record| matches!(
                record,
                JournalRecord::Destination(destination)
                    if destination.volume_id == volume_id
            )),
            "unsafe locator record must be retained for operator resolution"
        );
        journal.remove_destination(volume_id).await.unwrap();
    }

    #[cfg(unix)]
    {
        let volume_id = "vol-symlink";
        let artifact = runtime.join(format!("{volume_id}.img"));
        std::os::unix::fs::symlink(&outside, &artifact).unwrap();
        journal
            .persist_destination(&destination_record(volume_id, DestinationPhase::Receiving))
            .await
            .unwrap();
        let err = service
            .recover_destinations()
            .await
            .expect_err("symlink artifact escaping runtime_dir must fail closed");
        assert!(
            err.to_string()
                .contains("refused unsafe local destination locator"),
            "symlink containment refusal must be explained: {err}"
        );
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            b"do not delete outside",
            "symlink target outside runtime_dir must not be deleted"
        );
        assert!(
            std::fs::symlink_metadata(&artifact)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the symlink artifact itself must remain untouched"
        );
        assert_eq!(journal.load_all().await.unwrap().len(), 1);
    }
}

/// In-doubt intent (no pre-create absence proof) and backends that refuse
/// destroy fail closed loudly, retaining the journal record for operators.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn destination_recovery_fails_closed_on_ambiguous_or_unsupported_cleanup() {
    let amb_dir = tempfile::tempdir().unwrap();
    let amb_journal = MigrationJournal::for_runtime_dir(amb_dir.path());
    let mut ambiguous = destination_record("vol-ambiguous", DestinationPhase::Preparing);
    ambiguous.preexisting_artifact = None;
    amb_journal.persist_destination(&ambiguous).await.unwrap();
    let amb_backend = Arc::new(LocalFileBackend::new(amb_dir.path().to_path_buf()));
    let amb_service = StorageMigrationServiceImpl::new(
        amb_backend,
        amb_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let err = amb_service
        .recover_destinations()
        .await
        .expect_err("in-doubt Preparing intent must fail closed");
    assert!(
        err.to_string().contains("cannot prove whether"),
        "ambiguity must be explained: {err}"
    );
    assert_eq!(
        amb_journal.load_all().await.unwrap().len(),
        1,
        "in-doubt record must be retained for operator resolution"
    );

    let unsup_dir = tempfile::tempdir().unwrap();
    let unsup_journal = MigrationJournal::for_runtime_dir(unsup_dir.path());
    let mut unsupported = destination_record("vol-ceph", DestinationPhase::Receiving);
    unsupported.backend_id = "ceph".to_string();
    unsupported.backend_class = "ceph".to_string();
    unsupported.locator = "vol-ceph".to_string();
    unsup_journal
        .persist_destination(&unsupported)
        .await
        .unwrap();
    let unsup_backend = Arc::new(LocalFileBackend::new(unsup_dir.path().to_path_buf()));
    let unsup_service = StorageMigrationServiceImpl::new(
        unsup_backend,
        unsup_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let err = unsup_service
        .recover_destinations()
        .await
        .expect_err("unsupported backend destroy must fail closed");
    assert!(
        err.to_string().contains("could not destroy interrupted"),
        "operator cleanup boundary must be named: {err}"
    );
    assert_eq!(
        unsup_journal.load_all().await.unwrap().len(),
        1,
        "record must stay when cleanup cannot be proven"
    );

    // An existing artifact at InitMigration time is refused before any
    // journal intent or create/truncate happens.
    let pre_dir = tempfile::tempdir().unwrap();
    let pre_path = pre_dir.path().join("vol-existing.img");
    std::fs::write(&pre_path, b"keep me").unwrap();
    let journal = MigrationJournal::for_runtime_dir(pre_dir.path());
    let backend = Arc::new(LocalFileBackend::new(pre_dir.path().to_path_buf()));
    let service = StorageMigrationServiceImpl::new(
        backend,
        pre_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(StorageMigrationServiceServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("in-process server must serve");
    });
    let mut client = client(addr).await;
    let (tx, rx) = mpsc::channel(8);
    tx.send(init("vol-existing", BLOCK, token("vol-existing", BLOCK)))
        .await
        .unwrap();
    let status = match client.stream_blocks(ReceiverStream::new(rx)).await {
        Ok(_) => panic!("existing destination artifact must be refused"),
        Err(status) => status,
    };
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert_eq!(
        std::fs::read(&pre_path).unwrap(),
        b"keep me",
        "pre-existing destination artifact must not be truncated"
    );
    assert!(
        journal.load_all().await.unwrap().is_empty(),
        "refused pre-create check must not leave a journal record"
    );
    server.abort();
}

/// Corrupt journal state fails startup recovery loudly for both roles; an
/// absent journal directory is the normal empty state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupt_journal_fails_startup_recovery_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("migrations");
    std::fs::create_dir_all(&journal_dir).unwrap();
    std::fs::write(
        journal_dir.join("source-dm-vol-bad.json"),
        b"not valid json",
    )
    .unwrap();

    let backend = Arc::new(LocalFileBackend::new(dir.path().to_path_buf()));
    let svc = StorageServiceImpl::new(
        backend.clone(),
        Arc::new(SessionTable::new()),
        Arc::new(chv_observability::Metrics::new()),
        dir.path().to_path_buf(),
        vec!["local".to_string()],
        vec![],
        vec![],
        vec![],
        None,
    );
    let err = svc
        .recover_migrations()
        .await
        .expect_err("corrupt source journal must fail startup recovery");
    assert!(
        err.to_string().contains("corrupt migration journal entry"),
        "corruption must be reported: {err}"
    );

    let dest_svc = StorageMigrationServiceImpl::new(
        backend,
        dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let err = dest_svc
        .recover_destinations()
        .await
        .expect_err("corrupt destination journal must fail startup recovery");
    assert!(
        err.to_string().contains("corrupt migration journal entry"),
        "corruption must be reported: {err}"
    );

    let clean_dir = tempfile::tempdir().unwrap();
    assert!(!clean_dir.path().join("migrations").exists());
    let clean_journal = MigrationJournal::for_runtime_dir(clean_dir.path());
    assert!(clean_journal.load_all().await.unwrap().is_empty());
    assert!(!clean_journal.dir().exists());
}

/// A create failure after the pre-create stat proved absence must not blindly
/// destroy a path that an external writer created in the race window. The
/// service downgrades the journal intent to fail-closed ambiguous state and
/// leaves the artifact untouched for an operator.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn destination_create_race_fails_closed_without_destroying_external_artifact() {
    use async_trait::async_trait;
    use chv_common::types::{BackendLocator, DevicePolicy};
    use chv_errors::ChvError;
    use chv_stord_backends::{BackendHealth, StorageBackend, VolumeExport};

    struct RaceBackend {
        inner: LocalFileBackend,
        runtime_dir: std::path::PathBuf,
    }

    #[async_trait]
    impl StorageBackend for RaceBackend {
        async fn open(
            &self,
            volume_id: &str,
            locator: &BackendLocator,
            policy: &DevicePolicy,
        ) -> Result<VolumeExport, ChvError> {
            self.inner.open(volume_id, locator, policy).await
        }

        async fn close(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
            self.inner.close(volume_id, handle).await
        }

        async fn attach(
            &self,
            volume_id: &str,
            handle: &str,
            vm_id: &str,
        ) -> Result<VolumeExport, ChvError> {
            self.inner.attach(volume_id, handle, vm_id).await
        }

        async fn detach(
            &self,
            volume_id: &str,
            handle: &str,
            ownership: chv_common::AttachmentOwnership,
            force: bool,
        ) -> Result<(), ChvError> {
            self.inner.detach(volume_id, handle, ownership, force).await
        }

        async fn health(&self, volume_id: &str, handle: &str) -> Result<BackendHealth, ChvError> {
            self.inner.health(volume_id, handle).await
        }

        async fn stat_artifact(
            &self,
            volume_id: &str,
            locator: &BackendLocator,
        ) -> Result<chv_stord_backends::r#trait::ArtifactStat, ChvError> {
            self.inner.stat_artifact(volume_id, locator).await
        }

        fn supports_artifact_stat(&self, backend_class: &str) -> bool {
            self.inner.supports_artifact_stat(backend_class)
        }

        fn backend_id(&self) -> &'static str {
            self.inner.backend_id()
        }

        async fn resize(
            &self,
            volume_id: &str,
            handle: &str,
            new_size_bytes: u64,
        ) -> Result<(), ChvError> {
            self.inner.resize(volume_id, handle, new_size_bytes).await
        }

        async fn sync_volume(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
            self.inner.sync_volume(volume_id, handle).await
        }

        async fn verify_export(&self, locator: &BackendLocator) -> Result<(), ChvError> {
            self.inner.verify_export(locator).await
        }

        async fn prepare_snapshot(
            &self,
            volume_id: &str,
            handle: &str,
            ownership: chv_common::AttachmentOwnership,
            snapshot_name: &str,
        ) -> Result<(), ChvError> {
            self.inner
                .prepare_snapshot(volume_id, handle, ownership, snapshot_name)
                .await
        }

        async fn prepare_clone(
            &self,
            volume_id: &str,
            handle: &str,
            ownership: chv_common::AttachmentOwnership,
            clone_name: &str,
        ) -> Result<(), ChvError> {
            self.inner
                .prepare_clone(volume_id, handle, ownership, clone_name)
                .await
        }

        async fn restore_snapshot(
            &self,
            volume_id: &str,
            handle: &str,
            snapshot_name: &str,
        ) -> Result<(), ChvError> {
            self.inner
                .restore_snapshot(volume_id, handle, snapshot_name)
                .await
        }

        async fn delete_snapshot(
            &self,
            volume_id: &str,
            handle: &str,
            snapshot_name: &str,
        ) -> Result<(), ChvError> {
            self.inner
                .delete_snapshot(volume_id, handle, snapshot_name)
                .await
        }

        async fn destroy(&self, volume_id: &str, locator: &BackendLocator) -> Result<(), ChvError> {
            self.inner.destroy(volume_id, locator).await
        }

        async fn set_device_policy(
            &self,
            volume_id: &str,
            handle: &str,
            policy: &DevicePolicy,
        ) -> Result<(), ChvError> {
            self.inner
                .set_device_policy(volume_id, handle, policy)
                .await
        }

        async fn read_block(
            &self,
            volume_id: &str,
            handle: &str,
            offset: u64,
            length: u64,
        ) -> Result<Vec<u8>, ChvError> {
            self.inner
                .read_block(volume_id, handle, offset, length)
                .await
        }

        async fn write_block(
            &self,
            volume_id: &str,
            handle: &str,
            offset: u64,
            data: &[u8],
        ) -> Result<(), ChvError> {
            self.inner
                .write_block(volume_id, handle, offset, data)
                .await
        }

        async fn volume_size(&self, volume_id: &str, handle: &str) -> Result<u64, ChvError> {
            self.inner.volume_size(volume_id, handle).await
        }

        async fn create_receiving_volume(
            &self,
            volume_id: &str,
            _size_bytes: u64,
            _format: &str,
        ) -> Result<VolumeExport, ChvError> {
            let path = self.runtime_dir.join(format!("{volume_id}.img"));
            std::fs::write(&path, b"external writer raced create").unwrap();
            Err(ChvError::Internal {
                reason: "simulated create failure after external artifact appeared".to_string(),
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let external_path = dir.path().join("vol-race.img");
    let journal = MigrationJournal::for_runtime_dir(dir.path());
    let backend = Arc::new(RaceBackend {
        inner: LocalFileBackend::new(dir.path().to_path_buf()),
        runtime_dir: dir.path().to_path_buf(),
    });
    let service = StorageMigrationServiceImpl::new(
        backend,
        dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(StorageMigrationServiceServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("in-process server must serve");
    });
    let mut client = client(addr).await;
    let (tx, rx) = mpsc::channel(8);
    tx.send(init("vol-race", BLOCK, token("vol-race", BLOCK)))
        .await
        .unwrap();
    let status = match client.stream_blocks(ReceiverStream::new(rx)).await {
        Ok(_) => panic!("simulated create failure must fail the stream"),
        Err(status) => status,
    };
    assert_eq!(status.code(), tonic::Code::Internal);
    assert_eq!(
        std::fs::read(&external_path).unwrap(),
        b"external writer raced create",
        "create-failure cleanup must not destroy an artifact it cannot prove it created"
    );
    let records = journal.load_all().await.unwrap();
    assert!(
        matches!(
            records.as_slice(),
            [JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Preparing
                    && record.preexisting_artifact.is_none()
                    && record.error_message.contains("ownership is in doubt")
        ),
        "create-failure race must persist fail-closed ambiguous state: {records:?}"
    );
    // The ambiguous record blocks startup recovery loudly instead of deleting
    // the possibly external artifact.
    let backend = Arc::new(LocalFileBackend::new(dir.path().to_path_buf()));
    let restarted = StorageMigrationServiceImpl::new(
        backend,
        dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let err = restarted
        .recover_destinations()
        .await
        .expect_err("ambiguous create-failure record must fail closed");
    assert!(err.to_string().contains("cannot prove whether"));
    assert_eq!(
        std::fs::read(&external_path).unwrap(),
        b"external writer raced create"
    );
    server.abort();
}

/// Explicit CRC and finalize-digest rejections must durably persist the
/// `Retained` journal phase BEFORE their rejection Ack/FinalizeAck is
/// observable to the peer. Otherwise a crash immediately after the peer saw
/// the rejection would leave `Receiving(Some(false))` and restart recovery
/// would delete the retained partial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_rejections_persist_retained_before_ack_is_observable() {
    // --- CRC mismatch ---
    let crc_dir = tempfile::tempdir().unwrap();
    let crc_journal = MigrationJournal::for_runtime_dir(crc_dir.path());
    let crc_volume = "vol-order-crc";
    let crc_artifact = crc_dir.path().join(format!("{crc_volume}.img"));
    let crc_backend = Arc::new(LocalFileBackend::new(crc_dir.path().to_path_buf()));
    let crc_service = StorageMigrationServiceImpl::new(
        crc_backend,
        crc_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(StorageMigrationServiceServer::new(crc_service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("in-process server must serve");
    });
    let mut crc_client = client(addr).await;
    let (tx, rx) = mpsc::channel(8);
    tx.send(init(crc_volume, BLOCK, token(crc_volume, BLOCK)))
        .await
        .unwrap();
    let mut inbound = crc_client
        .stream_blocks(ReceiverStream::new(rx))
        .await
        .expect("valid InitMigration must open stream")
        .into_inner();
    expect_ready(&mut inbound, crc_volume).await;
    assert!(
        matches!(
            crc_journal.load_all().await.unwrap().as_slice(),
            [JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Receiving
        ),
        "precondition: record starts Receiving before rejection"
    );
    let bad_crc_chunk = MigrationMessage {
        payload: Some(migration_message::Payload::Chunk(BlockChunk {
            offset: 0,
            data: vec![0xCC; 64],
            crc32: 0,
            is_sparse: false,
            sequence_num: 1,
        })),
    };
    tx.send(bad_crc_chunk).await.unwrap();
    let ack = tokio::time::timeout(REQUEST_TIMEOUT, inbound.message())
        .await
        .expect("CRC rejection Ack must arrive promptly")
        .expect("stream must stay healthy")
        .expect("expected CRC rejection Ack");
    assert!(matches!(
        ack.payload,
        Some(migration_message::Payload::Ack(ref ack))
            if ack.status() == AckStatus::AckCrcMismatch
    ));
    let records = crc_journal.load_all().await.unwrap();
    assert!(
        matches!(
            records.as_slice(),
            [JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Retained
                    && record.error_message.contains("CRC mismatch")
        ),
        "journal must already be Retained when AckCrcMismatch is observable: {records:?}"
    );
    assert!(crc_artifact.exists());
    drop(tx);
    drop(inbound);
    server.abort();
    let crc_restarted_backend = Arc::new(LocalFileBackend::new(crc_dir.path().to_path_buf()));
    let crc_restarted = StorageMigrationServiceImpl::new(
        crc_restarted_backend,
        crc_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    assert_eq!(crc_restarted.recover_destinations().await.unwrap(), 0);
    assert!(
        crc_artifact.exists(),
        "restart recovery must preserve the retained CRC-rejected partial"
    );

    // --- finalize digest rejection ---
    let digest_dir = tempfile::tempdir().unwrap();
    let digest_journal = MigrationJournal::for_runtime_dir(digest_dir.path());
    let digest_volume = "vol-order-digest";
    let digest_artifact = digest_dir.path().join(format!("{digest_volume}.img"));
    let digest_backend = Arc::new(LocalFileBackend::new(digest_dir.path().to_path_buf()));
    let digest_service = StorageMigrationServiceImpl::new(
        digest_backend,
        digest_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(StorageMigrationServiceServer::new(digest_service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("in-process server must serve");
    });
    let mut digest_client = client(addr).await;
    let (tx, rx) = mpsc::channel(8);
    tx.send(init(digest_volume, BLOCK, token(digest_volume, BLOCK)))
        .await
        .unwrap();
    let mut inbound = digest_client
        .stream_blocks(ReceiverStream::new(rx))
        .await
        .expect("valid InitMigration must open stream")
        .into_inner();
    expect_ready(&mut inbound, digest_volume).await;
    tx.send(MigrationMessage {
        payload: Some(migration_message::Payload::FinalizeComplete(
            FinalizeComplete {
                total_bytes: BLOCK,
                total_chunks: 0,
                volume_checksum: b"not-a-valid-digest".to_vec(),
            },
        )),
    })
    .await
    .unwrap();
    let finalize_ack = tokio::time::timeout(REQUEST_TIMEOUT, inbound.message())
        .await
        .expect("FinalizeAck must arrive promptly")
        .expect("stream must stay healthy")
        .expect("expected FinalizeAck");
    let ack_message = match finalize_ack.payload {
        Some(migration_message::Payload::FinalizeAck(ack)) => {
            assert!(!ack.verified, "invalid digest must not verify");
            assert!(!ack.error_message.is_empty());
            ack.error_message
        }
        other => panic!("expected FinalizeAck, got {other:?}"),
    };
    let records = digest_journal.load_all().await.unwrap();
    assert!(
        matches!(
            records.as_slice(),
            [JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Retained
                    && record.error_message.contains("destination verification failed")
        ),
        "journal must already be Retained when FinalizeAck{{verified:false}} is observable: {records:?}; ack={ack_message}"
    );
    assert!(digest_artifact.exists());
    drop(tx);
    drop(inbound);
    server.abort();
    let digest_restarted_backend = Arc::new(LocalFileBackend::new(digest_dir.path().to_path_buf()));
    let digest_restarted = StorageMigrationServiceImpl::new(
        digest_restarted_backend,
        digest_dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    assert_eq!(digest_restarted.recover_destinations().await.unwrap(), 0);
    assert!(
        digest_artifact.exists(),
        "restart recovery must preserve the retained digest-rejected partial"
    );
}

/// An oversize volume_id rejected at the gRPC boundary must be a clean
/// InvalidArgument with NO pre-stat/journal-intent/artifact side effect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversize_volume_id_is_invalid_argument_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(LocalFileBackend::new(dir.path().to_path_buf()));
    let service = StorageMigrationServiceImpl::new(
        backend,
        dir.path().to_path_buf(),
        required_auth(),
        MigrationLimits::default(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(StorageMigrationServiceServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("in-process server must serve");
    });
    let mut client = client(addr).await;
    let max_dest_len = 255 - "destination-".len() - ".json".len();
    let over_limit = "v".repeat(max_dest_len + 1);
    let artifact = dir.path().join(format!("{over_limit}.img"));
    let (tx, rx) = mpsc::channel(8);
    // Validation happens before authorization, so the token need not carry
    // the oversize id.
    tx.send(init(&over_limit, BLOCK, token("vol-valid", BLOCK)))
        .await
        .unwrap();
    let status = match client.stream_blocks(ReceiverStream::new(rx)).await {
        Ok(_) => panic!("oversize volume_id must be rejected at the gRPC boundary"),
        Err(status) => status,
    };
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert!(
        status.message().contains("filename limit"),
        "boundary error must name the filename limit: {status}"
    );
    assert!(
        !artifact.exists(),
        "rejected id must not create a destination artifact"
    );
    assert!(
        !dir.path().join("migrations").exists(),
        "rejected id must not create a journal directory/intent"
    );
    server.abort();
}
