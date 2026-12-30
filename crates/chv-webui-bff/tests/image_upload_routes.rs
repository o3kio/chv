#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! #1208: BFF streamed image upload/delete routes and D2 placement
//! enforcement.
//!
//! Pins:
//! - authenticated multipart POST /v1/images/upload streams bounded chunks
//!   through MutationService::upload_image, persists the resulting node-local
//!   image metadata, and commits the adopted audit evidence;
//! - invalid metadata (missing/zero/oversized size, unsafe node id, wrong
//!   format, malformed checksum, missing/removed node, metadata bounds,
//!   metadata after the file) is refused before CP dispatch;
//! - stream size mismatches are refused without publishing a row;
//! - old-node/default MutationService upload/delete returns typed 501
//!   FEATURE_UNAVAILABLE;
//! - a node removed while the upload was in flight prevents the DB commit and
//!   triggers best-effort artifact reclaim;
//! - DELETE refuses usage_count / active VM image_ref / template / boot-set
//!   references with 409 IMAGE_IN_USE;
//! - uploaded rows reclaim through CP with truthful artifact fields, while
//!   legacy metadata-only JSON-import rows remain metadata-only deletable;
//! - VM create and template instantiation reject an uploaded image whose
//!   node_id differs from the selected placement node with 409
//!   IMAGE_NODE_MISMATCH, while NULL-node legacy image rows keep old behavior.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, BackupRepository,
    DesiredStateRepository, DriftReportRepository, EventRepository, ImageRepository,
    NetworkRepository, NodeRepository, NotificationOutboxRepository, ObservedStateRepository,
    OperationRepository, TopologyRepository,
};
use chv_webui_bff::mutations::{
    ImageDeleteResult, ImageDeleteSpec, ImageUploadChunk, ImageUploadResult, ImageUploadSpec,
    MutationService,
};
use chv_webui_bff::{AppState, BffError};
use sha2::{Digest as _, Sha256};
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};
use tower::ServiceExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadMode {
    Success,
    InsufficientStorage,
    FeatureUnavailable,
    LocalBackendRequired,
    InvalidResultFormat,
    InvalidResultSize,
    InvalidResultSha,
    InvalidResultPath,
    InvalidResultIdentity,
    /// Test-only misbehavior: report a published artifact even though the
    /// stream closed before Finish, to exercise handler-cancellation cleanup.
    SuccessWithoutFinish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteMode {
    Success,
    FeatureUnavailable,
    LocalBackendRequired,
    NodeUnavailable,
    OutcomeUnknown,
    CleanupNotConfirmed,
    CleanupAbsent,
    CleanupMismatchedIdentity,
    CleanupMismatchedPath,
    /// The artifact was removed, but the first delete attempt returns an
    /// invalid result shape so the BFF must keep a durable retry claim.
    RemovedWithInvalidResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteInterference {
    AddVmRef,
    ChangeDisplayName,
    SoftDeleteRow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UploadRecord {
    spec: ImageUploadSpec,
    bytes: Vec<u8>,
    finish_total: Option<u64>,
    stream_error: Option<String>,
    completed: bool,
}

struct RecordingState {
    uploads: Mutex<Vec<UploadRecord>>,
    deletes: Mutex<Vec<ImageDeleteSpec>>,
    releases: Mutex<Vec<String>>,
    upload_mode: Mutex<UploadMode>,
    delete_mode: Mutex<DeleteMode>,
    delete_interference: Mutex<Option<DeleteInterference>>,
    pool: Mutex<Option<SqlitePool>>,
    remove_node_on_upload: AtomicBool,
    release_failures: Mutex<usize>,
    upload_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    upload_gate_reached: AtomicBool,
    delete_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    delete_gate_reached: AtomicBool,
}

impl RecordingState {
    fn new() -> Self {
        Self {
            uploads: Mutex::new(Vec::new()),
            deletes: Mutex::new(Vec::new()),
            releases: Mutex::new(Vec::new()),
            upload_mode: Mutex::new(UploadMode::Success),
            delete_mode: Mutex::new(DeleteMode::Success),
            delete_interference: Mutex::new(None),
            pool: Mutex::new(None),
            remove_node_on_upload: AtomicBool::new(false),
            release_failures: Mutex::new(0),
            upload_gate: Mutex::new(None),
            upload_gate_reached: AtomicBool::new(false),
            delete_gate: Mutex::new(None),
            delete_gate_reached: AtomicBool::new(false),
        }
    }

    fn uploads(&self) -> Vec<UploadRecord> {
        self.uploads.lock().unwrap().clone()
    }

    fn deletes(&self) -> Vec<ImageDeleteSpec> {
        self.deletes.lock().unwrap().clone()
    }

    fn releases(&self) -> Vec<String> {
        self.releases.lock().unwrap().clone()
    }
}

struct RecordingMutations {
    state: Arc<RecordingState>,
}

#[async_trait]
impl MutationService for RecordingMutations {
    async fn mutate_vm(
        &self,
        _vm_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn migrate_vm(
        &self,
        _vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_vm(
        &self,
        _vm_id: String,
        _destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn restore_snapshot(
        &self,
        _vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn mutate_node(
        &self,
        _node_id: String,
        _action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_volume(
        &self,
        _volume_id: String,
        _action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn restore_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_network(
        &self,
        _network_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        unreachable!()
    }

    async fn upload_image(
        &self,
        spec: ImageUploadSpec,
        mut chunks: tokio::sync::mpsc::Receiver<Result<ImageUploadChunk, String>>,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<ImageUploadResult, BffError> {
        let index = {
            let mut uploads = self.state.uploads.lock().unwrap();
            uploads.push(UploadRecord {
                spec: spec.clone(),
                bytes: Vec::new(),
                finish_total: None,
                stream_error: None,
                completed: false,
            });
            uploads.len() - 1
        };
        while let Some(item) = chunks.recv().await {
            match item {
                Ok(ImageUploadChunk::Data(data)) => {
                    let mut uploads = self.state.uploads.lock().unwrap();
                    uploads[index].bytes.extend_from_slice(&data);
                }
                Ok(ImageUploadChunk::Finish { total_size_bytes }) => {
                    let mut uploads = self.state.uploads.lock().unwrap();
                    uploads[index].finish_total = Some(total_size_bytes);
                    uploads[index].completed = true;
                    break;
                }
                Err(error) => {
                    let mut uploads = self.state.uploads.lock().unwrap();
                    uploads[index].stream_error = Some(error);
                }
            }
        }
        let mode = *self.state.upload_mode.lock().unwrap();
        let completed = self.state.uploads.lock().unwrap()[index].completed;
        if !completed && mode != UploadMode::SuccessWithoutFinish {
            return Err(BffError::Internal(
                "image upload stream ended before finish".to_string(),
            ));
        }
        let refusal_gate = self.state.upload_gate.lock().unwrap().clone();
        if matches!(
            mode,
            UploadMode::FeatureUnavailable | UploadMode::LocalBackendRequired
        ) {
            if let Some(gate) = refusal_gate {
                self.state.upload_gate_reached.store(true, Ordering::SeqCst);
                gate.notified().await;
            }
        }
        if mode == UploadMode::FeatureUnavailable {
            return Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message:
                    "agent image RPC failed: code: 'Operation is not implemented or not supported'"
                        .to_string(),
            });
        }
        if mode == UploadMode::LocalBackendRequired {
            return Err(BffError::ClusterApi {
                status: 422,
                code: "IMAGE_LOCAL_BACKEND_REQUIRED".to_string(),
                message: "IMAGE_LOCAL_BACKEND_REQUIRED: streamed image upload requires the local stord backend; node backend is 'lvm'"
                    .to_string(),
            });
        }
        if self.state.remove_node_on_upload.load(Ordering::SeqCst) {
            let pool = self.state.pool.lock().unwrap().clone();
            if let Some(pool) = pool {
                sqlx::query(
                    "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
                     WHERE node_id = ?",
                )
                .bind(&spec.node_id)
                .execute(&pool)
                .await
                .expect("simulate node removal during upload");
            }
        }
        if mode == UploadMode::InsufficientStorage {
            return Err(BffError::ClusterApi {
                status: 507,
                code: "INSUFFICIENT_STORAGE".to_string(),
                message: "global image storage budget exceeded".to_string(),
            });
        }
        let bytes = {
            let uploads = self.state.uploads.lock().unwrap();
            uploads[index].bytes.clone()
        };
        let digest = hex::encode(Sha256::digest(&bytes));
        let mut result = ImageUploadResult {
            image_id: spec.image_id.clone(),
            node_id: spec.node_id.clone(),
            format: spec.format.clone(),
            size_bytes: spec.expected_size_bytes,
            sha256: format!("sha256:{digest}"),
            absolute_path: format!("/var/lib/chv/stord/images/{}.qcow2", spec.image_id),
            replayed: false,
        };
        match mode {
            UploadMode::Success => {}
            UploadMode::InvalidResultFormat => result.format = "raw".to_string(),
            UploadMode::InvalidResultSize => result.size_bytes += 1,
            UploadMode::InvalidResultSha => {
                result.sha256 = format!("sha256:{}", "0".repeat(64));
            }
            UploadMode::InvalidResultPath => {
                result.absolute_path =
                    format!("/var/lib/chv/stord/images/../{}.qcow2", spec.image_id);
            }
            UploadMode::InvalidResultIdentity => result.image_id = "img-other".to_string(),
            UploadMode::SuccessWithoutFinish => {}
            UploadMode::InsufficientStorage
            | UploadMode::FeatureUnavailable
            | UploadMode::LocalBackendRequired => unreachable!(),
        }
        let gate = self.state.upload_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            self.state.upload_gate_reached.store(true, Ordering::SeqCst);
            gate.notified().await;
        }
        Ok(result)
    }

    async fn delete_image(
        &self,
        spec: ImageDeleteSpec,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<ImageDeleteResult, BffError> {
        self.state.deletes.lock().unwrap().push(spec.clone());
        let interference = *self.state.delete_interference.lock().unwrap();
        if let Some(interference) = interference {
            if interference == DeleteInterference::AddVmRef {
                let pool = self.state.pool.lock().unwrap().clone().expect("pool");
                let vm_id = format!("vm-{}", spec.operation_id);
                sqlx::query(
                    "INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, 'n-1', 'race-vm')",
                )
                .bind(&vm_id)
                .execute(&pool)
                .await
                .expect("insert raced vm");
                sqlx::query(
                    "INSERT INTO vm_desired_state \
                     (vm_id, desired_generation, desired_status, target_node_id, image_ref) \
                     VALUES (?, 1, 'Running', 'n-1', ?)",
                )
                .bind(&vm_id)
                .bind(&spec.image_id)
                .execute(&pool)
                .await
                .expect("insert raced vm reference");
            } else if interference == DeleteInterference::ChangeDisplayName {
                let pool = self.state.pool.lock().unwrap().clone().expect("pool");
                sqlx::query(
                    "UPDATE images SET display_name = 'renamed-during-delete' WHERE image_id = ?",
                )
                .bind(&spec.image_id)
                .execute(&pool)
                .await
                .expect("rename image during delete");
            } else if interference == DeleteInterference::SoftDeleteRow {
                let pool = self.state.pool.lock().unwrap().clone().expect("pool");
                sqlx::query("UPDATE images SET status = 'deleted' WHERE image_id = ?")
                    .bind(&spec.image_id)
                    .execute(&pool)
                    .await
                    .expect("soft delete image during delete");
            }
        }
        let delete_gate = self.state.delete_gate.lock().unwrap().clone();
        if let Some(delete_gate) = delete_gate {
            self.state.delete_gate_reached.store(true, Ordering::SeqCst);
            delete_gate.notified().await;
        }
        let mode = *self.state.delete_mode.lock().unwrap();
        match mode {
            DeleteMode::Success
            | DeleteMode::CleanupNotConfirmed
            | DeleteMode::CleanupAbsent
            | DeleteMode::RemovedWithInvalidResult => {
                if mode == DeleteMode::RemovedWithInvalidResult {
                    return Ok(ImageDeleteResult {
                        image_id: "img-other".to_string(),
                        node_id: spec.node_id.clone(),
                        existed: true,
                        deleted: true,
                        replayed: false,
                        absolute_path: format!("/var/lib/chv/stord/images/{}.qcow2", spec.image_id),
                    });
                }
                let (existed, deleted) = match mode {
                    DeleteMode::Success => (true, true),
                    DeleteMode::CleanupNotConfirmed => (true, false),
                    DeleteMode::CleanupAbsent => (false, false),
                    _ => unreachable!(),
                };
                Ok(ImageDeleteResult {
                    image_id: spec.image_id.clone(),
                    node_id: spec.node_id.clone(),
                    existed,
                    deleted,
                    replayed: false,
                    absolute_path: format!("/var/lib/chv/stord/images/{}.qcow2", spec.image_id),
                })
            }
            DeleteMode::NodeUnavailable => Err(BffError::ClusterApi {
                status: 503,
                code: "NODE_UNAVAILABLE".to_string(),
                message: "node unavailable during image artifact delete".to_string(),
            }),
            DeleteMode::OutcomeUnknown => Err(BffError::ClusterApi {
                status: 502,
                code: "OUTCOME_UNKNOWN".to_string(),
                message: "image artifact delete outcome unknown".to_string(),
            }),
            DeleteMode::CleanupMismatchedIdentity => Ok(ImageDeleteResult {
                image_id: "img-other".to_string(),
                node_id: spec.node_id.clone(),
                existed: true,
                deleted: true,
                replayed: false,
                absolute_path: format!("/var/lib/chv/stord/images/{}.qcow2", spec.image_id),
            }),
            DeleteMode::CleanupMismatchedPath => Ok(ImageDeleteResult {
                image_id: spec.image_id.clone(),
                node_id: spec.node_id.clone(),
                existed: true,
                deleted: true,
                replayed: false,
                absolute_path: format!("/var/lib/chv/stord/images/../{}.qcow2", spec.image_id),
            }),
            DeleteMode::FeatureUnavailable => Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message:
                    "uploaded image artifact delete is not available through this mutation adapter"
                        .to_string(),
            }),
            DeleteMode::LocalBackendRequired => Err(BffError::ClusterApi {
                status: 422,
                code: "IMAGE_LOCAL_BACKEND_REQUIRED".to_string(),
                message: "IMAGE_LOCAL_BACKEND_REQUIRED: image artifact delete requires the local stord backend; node backend is 'lvm'"
                    .to_string(),
            }),
        }
    }

    async fn release_image_upload(&self, operation_id: &str) -> Result<(), BffError> {
        self.state
            .releases
            .lock()
            .unwrap()
            .push(operation_id.to_string());
        let mut failures = self.state.release_failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(BffError::Internal(
                "simulated upload reservation release failure".to_string(),
            ));
        }
        Ok(())
    }
}

/// Adapter that only implements the mandatory trait methods, so upload/delete
/// exercise the default fail-closed implementations (old-node behavior).
struct DefaultMutations;

#[async_trait]
impl MutationService for DefaultMutations {
    async fn mutate_vm(
        &self,
        _vm_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn migrate_vm(
        &self,
        _vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_vm(
        &self,
        _vm_id: String,
        _destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn restore_snapshot(
        &self,
        _vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn mutate_node(
        &self,
        _node_id: String,
        _action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_volume(
        &self,
        _volume_id: String,
        _action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn restore_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_network(
        &self,
        _network_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        unreachable!()
    }
}

async fn new_pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .expect("run migrations");
    chv_controlplane_store::test_util::seed_test_firmware_artifact(&pool).await;
    pool
}

fn state_with_pool(pool: SqlitePool, mutations: Arc<dyn MutationService>) -> AppState {
    AppState {
        network_vlan_enabled: false,
        pool: pool.clone(),
        node_repo: NodeRepository::new(pool.clone()),
        operation_repo: OperationRepository::new(pool.clone()),
        event_repo: EventRepository::new(pool.clone()),
        alert_repo: AlertRepository::new(pool.clone()),
        alert_rules: Arc::new(AlertRuleRepository::new(pool.clone())),
        notification_outbox: Arc::new(NotificationOutboxRepository::new(pool.clone())),
        alerting_max_rules: 200,
        notification_channels: chv_webui_bff::NotificationChannels {
            webhook: false,
            slack: false,
        },
        desired_state_repo: DesiredStateRepository::new(pool.clone()),
        observed_state_repo: ObservedStateRepository::new(pool.clone()),
        backup_repo: BackupRepository::new(pool.clone()),
        topology_repo: TopologyRepository::new(pool.clone()),
        network_repo: NetworkRepository::new(pool.clone()),
        image_repo: ImageRepository::new(pool.clone()),
        apply_runs: Arc::new(ApplyRunRepository::new(pool.clone())),
        drift_reports: Arc::new(DriftReportRepository::new(pool.clone())),
        netbox_config: Arc::new(
            chv_controlplane_store::NetboxProjectionConfigRepository::new(pool.clone()),
        ),
        netbox_runs: Arc::new(chv_controlplane_store::NetboxProjectionRunRepository::new(
            pool.clone(),
        )),
        mutations,
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-secret".to_string(),
        console_ticket_signer: None,
        console_transport: None,
        console_legacy_direct_enabled: false,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    }
}

async fn build_env() -> (AppState, Arc<RecordingState>) {
    let pool = new_pool().await;
    let recording = Arc::new(RecordingState::new());
    *recording.pool.lock().unwrap() = Some(pool.clone());
    let state = state_with_pool(
        pool,
        Arc::new(RecordingMutations {
            state: recording.clone(),
        }),
    );
    (state, recording)
}

async fn build_default_state() -> AppState {
    state_with_pool(new_pool().await, Arc::new(DefaultMutations))
}

async fn seed_operator(state: &AppState) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES ('u-op', 'op', 'x', 'operator', 0)",
    )
    .execute(&state.pool)
    .await
    .expect("seed user");

    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = chv_webui_bff::auth::Claims {
        sub: "u-op".to_string(),
        username: "op".to_string(),
        role: "operator".to_string(),
        exp,
        must_change_password: false,
        aud: None,
        token_version: None,
    };
    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(state.jwt_secret.as_bytes())
            .expect("test secret is non-empty"),
    )
    .expect("encode test token")
}

async fn seed_node(state: &AppState, node_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("seed node");
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
         VALUES (?, 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed node observed state");
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES (?, 'x86_64', 8, 17179869184, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

async fn seed_removed_node(state: &AppState, node_id: &str) {
    seed_node(state, node_id).await;
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE node_id = ?",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("mark node removed");
}

#[allow(clippy::too_many_arguments)]
async fn seed_image(
    state: &AppState,
    image_id: &str,
    name: &str,
    source_url: Option<&str>,
    node_id: Option<&str>,
    status: &str,
    usage_count: i64,
) {
    sqlx::query(
        "INSERT INTO images \
         (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, version, \
          usage_count, status, node_id, created_at, updated_at) \
         VALUES (?, ?, 'disk', 'qcow2', 32, ?, ?, '', '', ?, ?, ?, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(image_id)
    .bind(name)
    .bind(format!("sha256:{}", "a".repeat(64)))
    .bind(source_url)
    .bind(usage_count)
    .bind(status)
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed image");
}

#[allow(clippy::too_many_arguments)]
async fn seed_delete_recovery_state(
    state: &AppState,
    operation_id: &str,
    idempotency_key_suffix: Option<&str>,
    image_id: &str,
    node_id: &str,
    source_url: &str,
    display_name: &str,
    previous_status: &str,
    phase: &str,
    lease_unix_ms: i64,
    artifact_deleted: Option<bool>,
    artifact_existed: Option<bool>,
    artifact_replayed: Option<bool>,
    artifact_path: Option<&str>,
) {
    chv_webui_bff::handlers::images::ensure_image_recovery_schema(&state.pool)
        .await
        .expect("ensure recovery schema");
    let store_key = idempotency_key_suffix.map(|key| format!("image-delete:{key}"));
    let now = chv_common::now_unix_ms();
    if let Some(store_key) = store_key.as_deref() {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, correlation_id, requested_at, created_at, updated_at) \
             VALUES (?, ?, 'image', ?, 'ImageDelete', 'Running', 'u-op', ?, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(operation_id)
        .bind(store_key)
        .bind(image_id)
        .bind(image_id)
        .execute(&state.pool)
        .await
        .expect("seed image delete operation claim");
    }
    sqlx::query(
        "INSERT INTO image_delete_recovery \
         (operation_id, idempotency_store_key, image_id, node_id, source_url, display_name, \
          requested_by, previous_status, phase, artifact_deleted, artifact_existed, \
          artifact_replayed, artifact_path, last_error, lease_unix_ms, created_unix_ms, \
          updated_unix_ms) \
         VALUES (?, ?, ?, ?, ?, ?, 'u-op', ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)",
    )
    .bind(operation_id)
    .bind(store_key.as_deref())
    .bind(image_id)
    .bind(node_id)
    .bind(source_url)
    .bind(display_name)
    .bind(previous_status)
    .bind(phase)
    .bind(artifact_deleted.map(i64::from))
    .bind(artifact_existed.map(i64::from))
    .bind(artifact_replayed.map(i64::from))
    .bind(artifact_path)
    .bind(lease_unix_ms)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .expect("seed image delete recovery row");
}

fn qcow2_bytes() -> Vec<u8> {
    let mut bytes = b"QFI\xfb".to_vec();
    bytes.extend_from_slice(&[0u8; 3]);
    bytes.extend_from_slice(b"\x00\x00\x00\x03rest-of-disk");
    bytes
}

fn push_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .as_bytes(),
    );
}

fn push_file(body: &mut Vec<u8>, boundary: &str, filename: &str, file: &[u8]) {
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(b"\r\n");
}

fn finish_multipart(body: &mut Vec<u8>, boundary: &str) {
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
}

fn build_multipart(
    boundary: &str,
    fields: &[(&str, &str)],
    file: Option<(&str, &[u8])>,
    trailing: &[(&str, &str)],
) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        push_field(&mut body, boundary, name, value);
    }
    if let Some((filename, bytes)) = file {
        push_file(&mut body, boundary, filename, bytes);
    }
    for (name, value) in trailing {
        push_field(&mut body, boundary, name, value);
    }
    finish_multipart(&mut body, boundary);
    body
}

fn standard_upload_body(boundary: &str, node_id: &str, file: &[u8]) -> Vec<u8> {
    let size = file.len().to_string();
    build_multipart(
        boundary,
        &[
            ("name", "uploaded-one"),
            ("node_id", node_id),
            ("expected_size_bytes", &size),
            ("format", "qcow2"),
            ("os", "ubuntu"),
            ("architecture", "x86_64"),
        ],
        Some(("disk.qcow2", file)),
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
async fn send_multipart_with_headers(
    state: AppState,
    path: &str,
    token: Option<&str>,
    csrf: Option<&str>,
    boundary: &str,
    body: Vec<u8>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let mut builder = Request::builder().method("POST").uri(path).header(
        "content-type",
        format!("multipart/form-data; boundary={boundary}"),
    );
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let req = builder.body(Body::from(body)).unwrap();
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, body)
}

async fn send_multipart(
    state: AppState,
    path: &str,
    token: Option<&str>,
    csrf: Option<&str>,
    boundary: &str,
    body: Vec<u8>,
) -> (StatusCode, serde_json::Value) {
    send_multipart_with_headers(state, path, token, csrf, boundary, body, &[]).await
}

async fn send_json_with_headers(
    state: AppState,
    path: &str,
    token: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, body)
}

async fn send_json(
    state: AppState,
    path: &str,
    token: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    send_json_with_headers(state, path, token, body, &[]).await
}

async fn count(state: &AppState, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(&state.pool)
        .await
        .unwrap()
}

async fn audit_outbox_payloads(state: &AppState) -> Vec<serde_json::Value> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT payload FROM audit_outbox")
        .fetch_all(&state.pool)
        .await
        .expect("query audit outbox");
    rows.into_iter()
        .map(|row| serde_json::from_str(&row).expect("audit payload JSON"))
        .collect()
}

// ---------------------------------------------------------------------------
// Upload: happy path, malformed metadata, stream bounds, old-node, races
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upload_streams_qcow2_persists_metadata_and_commits_audit_evidence() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let file = qcow2_bytes();
    let digest = hex::encode(Sha256::digest(&file));
    let boundary = "upload-boundary";
    let size = file.len().to_string();
    let body = build_multipart(
        boundary,
        &[
            ("name", "uploaded-one"),
            ("node_id", "n-1"),
            ("expected_size_bytes", &size),
            ("format", "qcow2"),
            ("expected_sha256", &digest),
            ("os", "ubuntu"),
            ("architecture", "X86_64"),
        ],
        // A malicious client filename must never influence the stored path.
        Some(("../../escape.qcow2", &file)),
        &[],
    );

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "response: {response}");
    let image_id = response["image_id"].as_str().expect("image_id");
    assert!(chv_common::is_safe_id(image_id), "{image_id}");
    assert_eq!(response["name"], "uploaded-one");
    assert_eq!(response["node_id"], "n-1");
    assert_eq!(response["format"], "qcow2");
    assert_eq!(response["size_bytes"], file.len() as u64);
    assert_eq!(response["checksum"], format!("sha256:{digest}"));
    assert_eq!(
        response["source_url"],
        format!("/var/lib/chv/stord/images/{image_id}.qcow2")
    );
    assert_eq!(response["status"], "available");
    assert_eq!(response["os"], "ubuntu");
    assert_eq!(response["architecture"], "x86_64");
    assert_eq!(response["replayed"], false);
    assert!(
        !response["source_url"].as_str().unwrap().contains("escape"),
        "client filename must be ignored: {response}"
    );

    let (name, node_id, size_bytes, checksum, source_url, format, os, version, status): (
        String,
        Option<String>,
        i64,
        String,
        String,
        String,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT display_name, node_id, size_bytes, checksum, source_url, format, os, version, status \
         FROM images WHERE image_id = ?",
    )
    .bind(image_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(name, "uploaded-one");
    assert_eq!(node_id.as_deref(), Some("n-1"));
    assert_eq!(size_bytes, file.len() as i64);
    assert_eq!(checksum, format!("sha256:{digest}"));
    assert_eq!(
        source_url,
        format!("/var/lib/chv/stord/images/{image_id}.qcow2")
    );
    assert_eq!(format, "qcow2");
    assert_eq!(os, "ubuntu");
    assert_eq!(version, "x86_64");
    assert_eq!(status, "available");

    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1, "one CP upload call");
    let upload = &uploads[0];
    assert_eq!(upload.spec.image_id, image_id);
    assert_eq!(upload.spec.node_id, "n-1");
    assert_eq!(upload.spec.format, "qcow2");
    assert_eq!(upload.spec.expected_size_bytes, file.len() as u64);
    assert_eq!(
        upload.spec.expected_sha256.as_deref(),
        Some(format!("sha256:{digest}").as_str())
    );
    assert_eq!(upload.spec.requested_by, "u-op");
    assert!(chv_common::is_safe_id(&upload.spec.operation_id));
    assert_eq!(upload.bytes, file);
    assert_eq!(upload.finish_total, Some(file.len() as u64));
    assert!(upload.completed);
    assert_eq!(upload.stream_error, None);

    let payloads = audit_outbox_payloads(&state).await;
    let upload_audit = payloads
        .iter()
        .find(|payload| payload["action"] == "image.upload")
        .expect("image.upload audit row");
    assert_eq!(upload_audit["resource_kind"], "image");
    assert_eq!(upload_audit["resource_id"], image_id);
    assert_eq!(upload_audit["operation_id"], upload.spec.operation_id);
    assert_eq!(upload_audit["outcome"], "success");
    assert_eq!(upload_audit["status_code"], 200);
}

#[tokio::test]
async fn upload_requires_authentication_and_csrf_before_validation() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let file = qcow2_bytes();
    let boundary = "auth-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        None,
        boundary,
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    assert_eq!(response["code"], "CSRF_REJECTED");
    assert!(recording.uploads().is_empty());
    assert_eq!(count(&state, "images").await, 0);

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        None,
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{response}");
    assert!(recording.uploads().is_empty());
    assert_eq!(count(&state, "images").await, 0);
}

#[tokio::test]
async fn upload_rejects_invalid_metadata_and_nodes_before_dispatch() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_removed_node(&state, "n-removed").await;
    let file = qcow2_bytes();
    let boundary = "invalid-boundary";
    let valid_size = file.len().to_string();
    let oversized = (100u64 * 1024 * 1024 * 1024 + 1).to_string();
    let long_os = "x".repeat(1025);

    let cases: Vec<(&str, Vec<u8>, StatusCode, &str)> = vec![
        (
            "missing expected_size_bytes",
            build_multipart(
                boundary,
                &[("name", "img"), ("node_id", "n-1")],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "zero expected_size_bytes",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", "0"),
                ],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "oversized expected_size_bytes",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &oversized),
                ],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "unsafe traversal node id",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "../n-1"),
                    ("expected_size_bytes", &valid_size),
                ],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "non-qcow2 format",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &valid_size),
                    ("format", "raw"),
                ],
                Some(("disk.raw", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "malformed expected sha256",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &valid_size),
                    ("expected_sha256", "not-a-digest"),
                ],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "unknown node",
            standard_upload_body(boundary, "n-missing", &file),
            StatusCode::NOT_FOUND,
            "NODE_NOT_FOUND",
        ),
        (
            "removed node",
            standard_upload_body(boundary, "n-removed", &file),
            StatusCode::NOT_FOUND,
            "NODE_NOT_FOUND",
        ),
        (
            "missing file field",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &valid_size),
                ],
                None,
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "metadata after file",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &valid_size),
                ],
                Some(("disk.qcow2", &file)),
                &[("format", "qcow2")],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "duplicate metadata field",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("name", "img-two"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &valid_size),
                ],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            "metadata field over bound",
            build_multipart(
                boundary,
                &[
                    ("name", "img"),
                    ("node_id", "n-1"),
                    ("expected_size_bytes", &valid_size),
                    ("os", &long_os),
                ],
                Some(("disk.qcow2", &file)),
                &[],
            ),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
    ];

    for (label, body, expected_status, expected_code) in cases {
        let (status, response) = send_multipart(
            state.clone(),
            "/v1/images/upload",
            Some(&token),
            Some("upload-csrf"),
            boundary,
            body,
        )
        .await;
        assert_eq!(status, expected_status, "{label}: {response}");
        assert_eq!(response["code"], expected_code, "{label}: {response}");
        assert_eq!(
            count(&state, "images").await,
            0,
            "{label} journaled an image"
        );
    }
    // Metadata validation and node checks run before the file field and must
    // never dispatch. A trailing-field refusal happens after the file stream
    // has begun, so the spawned upload task may have started, but it must
    // never receive Finish and therefore cannot publish.
    assert!(
        recording
            .uploads()
            .iter()
            .all(|upload| upload.finish_total.is_none()),
        "refused uploads must never finish or publish: {:?}",
        recording.uploads()
    );
}

#[tokio::test]
async fn upload_size_mismatches_are_refused_without_finishing_or_publishing() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let file = qcow2_bytes();
    let boundary = "size-boundary";

    // More bytes than declared.
    let too_small_declared = (file.len() - 1).to_string();
    let too_many = build_multipart(
        boundary,
        &[
            ("name", "img"),
            ("node_id", "n-1"),
            ("expected_size_bytes", &too_small_declared),
        ],
        Some(("disk.qcow2", &file)),
        &[],
    );
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        too_many,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "IMAGE_SIZE_MISMATCH");
    assert_eq!(count(&state, "images").await, 0);
    assert!(recording
        .uploads()
        .iter()
        .all(|upload| upload.finish_total.is_none()));

    // Fewer bytes than declared.
    let too_large_declared = (file.len() + 1).to_string();
    let too_few = build_multipart(
        boundary,
        &[
            ("name", "img-too-few"),
            ("node_id", "n-1"),
            ("expected_size_bytes", &too_large_declared),
        ],
        Some(("disk.qcow2", &file)),
        &[],
    );
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        too_few,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "IMAGE_SIZE_MISMATCH");
    assert_eq!(count(&state, "images").await, 0);
    assert!(recording
        .uploads()
        .iter()
        .all(|upload| upload.finish_total.is_none()));
}

#[tokio::test]
async fn upload_maps_default_old_node_adapter_to_501_and_commits_nothing() {
    let state = build_default_state().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let file = qcow2_bytes();
    let boundary = "old-node-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");
    assert_eq!(count(&state, "images").await, 0);
    let phase: Option<String> =
        sqlx::query_scalar("SELECT phase FROM image_upload_recovery LIMIT 1")
            .fetch_optional(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        phase.as_deref(),
        Some("released"),
        "default old-node refusal must converge without cleanup_pending"
    );
}

async fn assert_pre_publication_refusal_converges(
    mode: UploadMode,
    expected_status: StatusCode,
    expected_code: &str,
) {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.upload_mode.lock().unwrap() = mode;
    let file = qcow2_bytes();
    let boundary = format!("pre-publication-refusal-{expected_code}");
    let body = standard_upload_body(&boundary, "n-1", &file);

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        &boundary,
        body,
    )
    .await;
    assert_eq!(status, expected_status, "{response}");
    assert_eq!(response["code"], expected_code);
    assert_eq!(count(&state, "images").await, 0);
    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1);
    let operation_id = uploads[0].spec.operation_id.clone();
    assert!(
        recording.deletes().is_empty(),
        "{expected_code}: definitive pre-publication refusal must not issue an artifact delete"
    );
    assert_eq!(recording.releases(), vec![operation_id.clone()]);
    let (phase, last_error, lease_owner, lease_unix_ms): (
        String,
        Option<String>,
        Option<String>,
        i64,
    ) = sqlx::query_as(
        "SELECT phase, last_error, lease_owner, lease_unix_ms \
         FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "released", "{expected_code}");
    assert_eq!(last_error, None, "{expected_code}");
    assert_eq!(lease_owner, None, "{expected_code}");
    assert_eq!(lease_unix_ms, 0, "{expected_code}");

    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await,
        0,
        "{expected_code}: terminal release must not replay"
    );
    assert!(recording.deletes().is_empty(), "{expected_code}");
    assert_eq!(recording.releases(), vec![operation_id]);
}

#[tokio::test]
async fn upload_old_node_501_refusal_converges_without_artifact_delete() {
    assert_pre_publication_refusal_converges(
        UploadMode::FeatureUnavailable,
        StatusCode::NOT_IMPLEMENTED,
        "FEATURE_UNAVAILABLE",
    )
    .await;
}

#[tokio::test]
async fn upload_nonlocal_422_refusal_converges_without_artifact_delete() {
    assert_pre_publication_refusal_converges(
        UploadMode::LocalBackendRequired,
        StatusCode::UNPROCESSABLE_ENTITY,
        "IMAGE_LOCAL_BACKEND_REQUIRED",
    )
    .await;
}

#[tokio::test]
async fn persisted_pre_publication_refusal_recovery_releases_without_delete() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.upload_mode.lock().unwrap() = UploadMode::LocalBackendRequired;
    *recording.release_failures.lock().unwrap() = 1;
    let file = qcow2_bytes();
    let boundary = "persisted-refusal-release-failure";
    let body = standard_upload_body(boundary, "n-1", &file);
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "IMAGE_LOCAL_BACKEND_REQUIRED");
    let uploads = recording.uploads();
    let operation_id = uploads[0].spec.operation_id.clone();
    assert!(recording.deletes().is_empty());
    assert_eq!(recording.releases(), vec![operation_id.clone()]);
    let (phase, last_error): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, last_error FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "cleanup_confirmed");
    assert!(last_error.is_some());

    let processed = chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await;
    assert_eq!(processed, 1);
    assert!(
        recording.deletes().is_empty(),
        "persisted pre-publication absence proof must never call delete"
    );
    assert_eq!(
        recording.releases(),
        vec![operation_id.clone(), operation_id.clone()]
    );
    let (phase, last_error, lease_owner): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT phase, last_error, lease_owner FROM image_upload_recovery \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        (phase.as_str(), last_error, lease_owner),
        ("released", None, None)
    );
}

#[tokio::test]
async fn upload_refusal_transition_failure_retries_proof_via_drop_monitor_without_delete() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.upload_mode.lock().unwrap() = UploadMode::FeatureUnavailable;
    chv_webui_bff::handlers::images::ensure_image_recovery_schema(&state.pool)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE upload_refusal_transition_failures (remaining INTEGER NOT NULL)")
        .execute(&state.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO upload_refusal_transition_failures (remaining) VALUES (1)")
        .execute(&state.pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER upload_refusal_transition_failure \
         BEFORE UPDATE ON image_upload_recovery \
         WHEN NEW.phase = 'cleanup_confirmed' \
         BEGIN \
             UPDATE upload_refusal_transition_failures SET remaining = remaining - 1; \
             SELECT CASE WHEN (SELECT remaining FROM upload_refusal_transition_failures) >= 0 \
                         THEN RAISE(FAIL, 'simulated proof transition failure') END; \
         END",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let file = qcow2_bytes();
    let boundary = "transition-failure-drop-retry";
    let body = standard_upload_body(boundary, "n-1", &file);
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");
    let uploads = recording.uploads();
    let operation_id = uploads[0].spec.operation_id.clone();

    let mut phase = String::new();
    for _ in 0..200 {
        phase =
            sqlx::query_scalar("SELECT phase FROM image_upload_recovery WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        if phase == "released" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        phase, "released",
        "drop monitor must retry proof persistence after finish transition failed"
    );
    let remaining: i64 =
        sqlx::query_scalar("SELECT remaining FROM upload_refusal_transition_failures")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        remaining, -1,
        "the finish-path cleanup_confirmed transition must have failed once and the drop-monitor retry succeeded"
    );
    assert!(
        recording.deletes().is_empty(),
        "definitive pre-publication refusal must never issue artifact delete"
    );
    assert_eq!(recording.releases(), vec![operation_id.clone()]);
    let (phase, last_error, owner): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT phase, last_error, lease_owner FROM image_upload_recovery \
         WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (phase.as_str(), last_error, owner),
        ("released", None, None)
    );
    assert_eq!(
        count(
            &state,
            "image_upload_recovery WHERE phase = 'cleanup_pending'"
        )
        .await,
        0
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await,
        0
    );
    assert!(recording.deletes().is_empty());
    assert_eq!(recording.releases(), vec![operation_id]);
}

#[tokio::test]
async fn cancelled_upload_definitive_refusal_drop_monitor_releases_without_delete() {
    for (mode, expected_code) in [
        (UploadMode::FeatureUnavailable, "FEATURE_UNAVAILABLE"),
        (
            UploadMode::LocalBackendRequired,
            "IMAGE_LOCAL_BACKEND_REQUIRED",
        ),
    ] {
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        *recording.upload_mode.lock().unwrap() = mode;
        let gate = Arc::new(tokio::sync::Notify::new());
        *recording.upload_gate.lock().unwrap() = Some(gate.clone());
        let file = qcow2_bytes();
        let boundary = format!("cancel-definitive-refusal-{expected_code}");
        let body = standard_upload_body(&boundary, "n-1", &file);
        let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
        let req = Request::builder()
            .method("POST")
            .uri("/v1/images/upload")
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("x-csrf-token", "upload-csrf")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body))
            .unwrap();
        let request_task = tokio::spawn(async move { app.oneshot(req).await });
        for _ in 0..200 {
            if recording.upload_gate_reached.load(Ordering::SeqCst)
                && recording
                    .uploads()
                    .first()
                    .is_some_and(|upload| upload.completed)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            recording.upload_gate_reached.load(Ordering::SeqCst),
            "{expected_code}: mock must be blocked before returning refusal"
        );
        let uploads = recording.uploads();
        assert_eq!(uploads.len(), 1);
        let operation_id = uploads[0].spec.operation_id.clone();

        // Cancel the HTTP handler while the spawned upload task is still
        // blocked before returning the definitive refusal.
        request_task.abort();
        let _ = request_task.await;
        gate.notify_one();

        let mut releases = Vec::new();
        let mut phase = String::new();
        for _ in 0..200 {
            releases = recording.releases();
            phase = sqlx::query_scalar(
                "SELECT phase FROM image_upload_recovery WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
            if !releases.is_empty() && phase == "released" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            recording.deletes().is_empty(),
            "{expected_code}: drop monitor must not delete an unpublished artifact"
        );
        assert_eq!(
            releases,
            vec![operation_id.clone()],
            "{expected_code}: reservation must release exactly once"
        );
        assert_eq!(phase, "released", "{expected_code}");
        let (last_error, owner): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT last_error, lease_owner FROM image_upload_recovery WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!((last_error, owner), (None, None), "{expected_code}");
        assert_eq!(
            count(
                &state,
                "image_upload_recovery WHERE phase = 'cleanup_pending'"
            )
            .await,
            0,
            "{expected_code}"
        );
        assert_eq!(count(&state, "images").await, 0, "{expected_code}");
        assert_eq!(
            chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await,
            0,
            "{expected_code}"
        );
        assert!(recording.deletes().is_empty(), "{expected_code}");
        assert_eq!(recording.releases(), vec![operation_id], "{expected_code}");
    }
}

#[tokio::test]
async fn upload_non_definitive_failure_retains_cleanup_pending_when_delete_refused() {
    for (label, delete_mode, expected_delete_code) in [
        (
            "delete-422",
            DeleteMode::LocalBackendRequired,
            "IMAGE_LOCAL_BACKEND_REQUIRED",
        ),
        (
            "delete-501",
            DeleteMode::FeatureUnavailable,
            "FEATURE_UNAVAILABLE",
        ),
    ] {
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        *recording.upload_mode.lock().unwrap() = UploadMode::InsufficientStorage;
        let file = qcow2_bytes();
        let boundary = format!("non-definitive-{label}");
        let body = standard_upload_body(&boundary, "n-1", &file);
        let (status, response) = send_multipart(
            state.clone(),
            "/v1/images/upload",
            Some(&token),
            Some("upload-csrf"),
            &boundary,
            body,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INSUFFICIENT_STORAGE,
            "{label}: {response}"
        );
        let uploads = recording.uploads();
        let operation_id = uploads[0].spec.operation_id.clone();
        let phase: String =
            sqlx::query_scalar("SELECT phase FROM image_upload_recovery WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(phase, "cleanup_pending", "{label}");
        assert!(recording.releases().is_empty(), "{label}");

        *recording.delete_mode.lock().unwrap() = delete_mode;
        let processed = chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await;
        assert_eq!(processed, 0, "{label}");
        assert_eq!(
            recording.deletes().len(),
            1,
            "{label}: delete must be attempted"
        );
        assert_eq!(recording.deletes()[0].operation_id, operation_id, "{label}");
        assert!(
            recording.releases().is_empty(),
            "{label}: delete refusal must not be treated as absence proof in generic cleanup"
        );
        let (phase, last_error): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, last_error FROM image_upload_recovery WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(phase, "cleanup_pending", "{label}");
        assert!(
            last_error
                .as_deref()
                .is_some_and(|error| error.contains(expected_delete_code)),
            "{label}: last_error must retain the delete refusal: {last_error:?}"
        );
    }
}

#[tokio::test]
async fn upload_post_publish_failure_calls_delete_and_retains_cleanup_pending() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.upload_mode.lock().unwrap() = UploadMode::SuccessWithoutFinish;
    *recording.delete_mode.lock().unwrap() = DeleteMode::OutcomeUnknown;
    let file = qcow2_bytes();
    let boundary = "post-publish-delete-unknown";
    let size = file.len().to_string();
    let body = build_multipart(
        boundary,
        &[
            ("name", "uploaded-one"),
            ("node_id", "n-1"),
            ("expected_size_bytes", &size),
            ("format", "qcow2"),
        ],
        Some(("disk.qcow2", &file)),
        &[("late", "refused")],
    );
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert_eq!(count(&state, "images").await, 0);
    let uploads = recording.uploads();
    let operation_id = uploads[0].spec.operation_id.clone();
    let mut deletes = Vec::new();
    for _ in 0..100 {
        deletes = recording.deletes();
        if !deletes.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(deletes.len(), 1, "post-publish cleanup must call delete");
    assert_eq!(deletes[0].operation_id, operation_id);
    assert!(
        recording.releases().is_empty(),
        "ambiguous delete must not release the upload reservation"
    );
    let (phase, last_error): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, last_error FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "cleanup_pending");
    assert!(
        last_error
            .as_deref()
            .is_some_and(|error| error.contains("OUTCOME_UNKNOWN")),
        "unexpected last_error: {last_error:?}"
    );
}

#[tokio::test]
async fn upload_propagates_cp_storage_refusal_without_publishing_row() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.upload_mode.lock().unwrap() = UploadMode::InsufficientStorage;
    let file = qcow2_bytes();
    let boundary = "budget-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{response}");
    assert_eq!(response["code"], "INSUFFICIENT_STORAGE");
    assert_eq!(count(&state, "images").await, 0);
}

#[tokio::test]
async fn upload_node_removed_mid_flight_refuses_and_reclaims_artifact() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    recording
        .remove_node_on_upload
        .store(true, Ordering::SeqCst);
    let file = qcow2_bytes();
    let boundary = "race-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    assert_eq!(response["code"], "NODE_NOT_FOUND");
    assert_eq!(count(&state, "images").await, 0, "no row committed");
    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1);
    let deletes = recording.deletes();
    assert_eq!(deletes.len(), 1, "best-effort reclaim after node race");
    assert_eq!(deletes[0].image_id, uploads[0].spec.image_id);
    assert_eq!(deletes[0].node_id, "n-1");
    assert_eq!(deletes[0].requested_by, "u-op");
}

// ---------------------------------------------------------------------------
// Delete/reclaim: reference protection, uploaded vs metadata-only, failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn delete_refuses_every_active_reference_class_with_409() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;

    seed_image(
        &state,
        "img-used",
        "used-image",
        Some("/tmp/used.qcow2"),
        None,
        "available",
        1,
    )
    .await;
    seed_image(
        &state,
        "img-vm-ref",
        "vm-image",
        Some("/tmp/vm.qcow2"),
        None,
        "available",
        0,
    )
    .await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-ref', 'n-1', 'vm-ref')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, cpu_count, memory_bytes, target_node_id, image_ref) \
         VALUES ('vm-ref', 1, 1, 536870912, 'n-1', 'img-vm-ref')",
    )
    .execute(&state.pool)
    .await
    .expect("seed desired state reference");

    seed_image(
        &state,
        "img-template",
        "template-image",
        Some("/tmp/template.qcow2"),
        None,
        "available",
        0,
    )
    .await;
    sqlx::query(
        "INSERT INTO vm_templates \
         (template_id, name, cpu_count, memory_bytes, disk_size_bytes, image_id) \
         VALUES ('tpl-ref', 'tpl-ref', 1, 536870912, 10737418240, 'img-template')",
    )
    .execute(&state.pool)
    .await
    .expect("seed template reference");

    seed_image(
        &state,
        "img-boot-set",
        "boot-set-image",
        Some("/tmp/boot.qcow2"),
        None,
        "available",
        0,
    )
    .await;
    sqlx::query(
        "INSERT INTO image_boot_sets \
         (image_id, boot_set_digest, architecture, kernel_release, source_image_digest, kernel_digest) \
         VALUES ('img-boot-set', 'boot-digest', 'x86_64', '6.1.0', 'source-digest', 'kernel-digest')",
    )
    .execute(&state.pool)
    .await
    .expect("seed boot set reference");

    for image_id in ["img-used", "img-vm-ref", "img-template", "img-boot-set"] {
        let (status, response) = send_json(
            state.clone(),
            "/v1/images/delete",
            &token,
            &format!(r#"{{"image_id":"{image_id}"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{image_id}: {response}");
        assert_eq!(response["code"], "IMAGE_IN_USE", "{image_id}: {response}");
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = ?")
                .bind(image_id)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "available", "{image_id} must stay visible");
    }
    assert!(
        recording.deletes().is_empty(),
        "refused deletes must not reclaim node artifacts"
    );
}

#[tokio::test]
async fn delete_uploaded_image_reclaims_artifact_and_is_not_repeatable() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-uploaded",
        "uploaded-image",
        Some("/var/lib/chv/stord/images/img-uploaded.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;

    let (status, response) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-uploaded"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["deleted"], true);
    assert_eq!(response["image_id"], "img-uploaded");
    assert_eq!(response["was_in_use"], false);
    assert_eq!(response["usage_count"], 0);
    assert_eq!(response["node_id"], "n-1");
    assert_eq!(response["metadata_only"], false);
    assert_eq!(response["artifact_deleted"], true);
    assert_eq!(response["artifact_existed"], true);
    assert_eq!(response["artifact_replayed"], false);
    assert_eq!(
        response["artifact_path"],
        "/var/lib/chv/stord/images/img-uploaded.qcow2"
    );

    let deletes = recording.deletes();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].image_id, "img-uploaded");
    assert_eq!(deletes[0].node_id, "n-1");
    assert_eq!(deletes[0].requested_by, "u-op");
    assert!(chv_common::is_safe_id(&deletes[0].operation_id));

    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-uploaded'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "deleted");

    let payloads = audit_outbox_payloads(&state).await;
    let delete_audit = payloads
        .iter()
        .find(|payload| payload["action"] == "image.delete")
        .expect("image.delete audit row");
    assert_eq!(delete_audit["resource_kind"], "image");
    assert_eq!(delete_audit["resource_id"], "img-uploaded");
    assert_eq!(delete_audit["operation_id"], deletes[0].operation_id);
    assert_eq!(delete_audit["outcome"], "success");

    let (status, response) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-uploaded"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    assert_eq!(recording.deletes().len(), 1, "soft-deleted row is gone");
}

#[tokio::test]
async fn json_import_remains_metadata_only_deletable_without_artifact_call() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;

    let (status, imported) = send_json(
        state.clone(),
        "/v1/images/import",
        &token,
        r#"{"name":"legacy-import","source_url":"file:///tmp/legacy.qcow2","format":"qcow2","os":"debian","architecture":"amd64"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let image_id = imported["image_id"].as_str().expect("image_id").to_string();
    assert_eq!(imported["source_url"], "/tmp/legacy.qcow2");
    assert_eq!(imported["status"], "available");
    let node_id: Option<String> =
        sqlx::query_scalar("SELECT node_id FROM images WHERE image_id = ?")
            .bind(&image_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(node_id, None, "JSON import stays metadata-only");

    let (status, deleted) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        &format!(r#"{{"image_id":"{image_id}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["metadata_only"], true);
    assert_eq!(deleted["node_id"], serde_json::Value::Null);
    assert_eq!(deleted["artifact_deleted"], false);
    assert_eq!(deleted["artifact_existed"], false);
    assert_eq!(deleted["artifact_replayed"], false);
    assert_eq!(deleted["artifact_path"], serde_json::Value::Null);
    assert!(
        recording.deletes().is_empty(),
        "metadata-only rows must not call CP artifact delete"
    );
}

#[tokio::test]
async fn delete_artifact_failure_preserves_image_row_and_reports_error() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-fail-delete",
        "fail-delete",
        Some("/var/lib/chv/stord/images/img-fail-delete.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;
    *recording.delete_mode.lock().unwrap() = DeleteMode::FeatureUnavailable;

    let (status, response) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-fail-delete"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");
    assert_eq!(recording.deletes().len(), 1);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-fail-delete'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        stored_status, "available",
        "failed reclaim must not hide the row"
    );
}

// ---------------------------------------------------------------------------
// D2 placement enforcement: VM create and template instantiation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn vm_create_rejects_uploaded_image_node_placement_mismatch() {
    let (state, _recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-a").await;
    seed_node(&state, "n-b").await;
    seed_image(
        &state,
        "img-node-b",
        "node-b-image",
        Some("/var/lib/chv/stord/images/img-node-b.qcow2"),
        Some("n-b"),
        "available",
        0,
    )
    .await;
    seed_image(
        &state,
        "img-legacy",
        "legacy-image",
        Some("/tmp/legacy.qcow2"),
        None,
        "available",
        0,
    )
    .await;

    let (status, response) = send_json(
        state.clone(),
        "/v1/vms/create",
        &token,
        r#"{"name":"vm-mismatch","image_ref":"img-node-b","node_id":"n-a"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "IMAGE_NODE_MISMATCH");
    assert_eq!(count(&state, "vms").await, 0, "refusal journals nothing");
    assert_eq!(count(&state, "placement_decisions").await, 0);

    let (status, response) = send_json(
        state.clone(),
        "/v1/vms/create",
        &token,
        r#"{"name":"vm-match","image_ref":"img-node-b","node_id":"n-b"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let vm_id = response["vm_id"].as_str().expect("vm_id");
    let node_id: String = sqlx::query_scalar("SELECT node_id FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(node_id, "n-b");

    // Legacy/admin metadata-only images (node_id NULL) keep old behavior.
    let (status, response) = send_json(
        state.clone(),
        "/v1/vms/create",
        &token,
        r#"{"name":"vm-legacy","image_ref":"img-legacy","node_id":"n-a"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

#[tokio::test]
async fn template_clone_rejects_uploaded_image_node_placement_mismatch() {
    let (state, _recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-a").await;
    seed_node(&state, "n-b").await;
    seed_image(
        &state,
        "img-tpl-node-b",
        "template-node-b-image",
        Some("/var/lib/chv/stord/images/img-tpl-node-b.qcow2"),
        Some("n-b"),
        "available",
        0,
    )
    .await;
    sqlx::query(
        "INSERT INTO vm_templates \
         (template_id, name, cpu_count, memory_bytes, disk_size_bytes, image_id) \
         VALUES ('tpl-1208', 'tpl-1208', 1, 536870912, 10737418240, 'img-tpl-node-b')",
    )
    .execute(&state.pool)
    .await
    .expect("seed template");

    let (status, response) = send_json(
        state.clone(),
        "/v1/vm-templates/tpl-1208/clone",
        &token,
        r#"{"name":"inst-mismatch","node_id":"n-a"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "IMAGE_NODE_MISMATCH");
    assert_eq!(count(&state, "vms").await, 0, "refusal journals nothing");
    assert_eq!(count(&state, "placement_decisions").await, 0);

    let (status, response) = send_json(
        state.clone(),
        "/v1/vm-templates/tpl-1208/clone",
        &token,
        r#"{"name":"inst-match","node_id":"n-b"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let vm_id = response["vm_id"].as_str().expect("vm_id");
    let node_id: String = sqlx::query_scalar("SELECT node_id FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(node_id, "n-b");
}

// ---------------------------------------------------------------------------
// Deep-review regressions: body limit, cleanup/release, refs, delete claims,
// in-transaction image re-check, and caller idempotency keys
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upload_accepts_multipart_body_larger_than_axum_default_limit() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let mut file = qcow2_bytes();
    file.resize(2 * 1024 * 1024 + 4096, 0x5a);
    let boundary = "large-upload-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);
    assert!(
        body.len() > 2 * 1024 * 1024,
        "multipart body must exceed axum's default 2 MiB limit"
    );

    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["size_bytes"], file.len() as u64);
    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].bytes, file);
}

#[tokio::test]
async fn delete_ignores_null_and_empty_vm_and_template_image_refs() {
    let (state, _recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-clean",
        "clean-image",
        Some("/var/lib/chv/stord/images/img-clean.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;
    for (vm_id, image_ref_sql) in [
        ("vm-null-ref", "NULL"),
        ("vm-empty-ref", "''"),
        ("vm-blank-ref", "'   '"),
    ] {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, 'n-1', ?)")
            .bind(vm_id)
            .bind(vm_id)
            .execute(&state.pool)
            .await
            .expect("seed vm");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_status, target_node_id, image_ref) \
             VALUES (?, 1, 'Running', 'n-1', {image_ref_sql})"
        )))
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("seed desired state");
    }
    for template_id in ["tpl-null-ref", "tpl-empty-ref"] {
        sqlx::query(
            "INSERT INTO vm_templates \
             (template_id, name, cpu_count, memory_bytes, disk_size_bytes, image_id) \
             VALUES (?, ?, 1, 536870912, 10737418240, ?)",
        )
        .bind(template_id)
        .bind(template_id)
        .bind(if template_id == "tpl-null-ref" {
            None
        } else {
            Some("")
        })
        .execute(&state.pool)
        .await
        .expect("seed template");
    }

    let (status, response) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-clean"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["deleted"], true);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-clean'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "deleted");
}

#[tokio::test]
async fn upload_invalid_cp_result_reclaims_artifact_and_releases_reservation() {
    for (label, mode) in [
        ("format", UploadMode::InvalidResultFormat),
        ("size", UploadMode::InvalidResultSize),
        ("sha", UploadMode::InvalidResultSha),
        ("path", UploadMode::InvalidResultPath),
        ("identity", UploadMode::InvalidResultIdentity),
    ] {
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        *recording.upload_mode.lock().unwrap() = mode;
        let file = qcow2_bytes();
        let digest = hex::encode(Sha256::digest(&file));
        let boundary = "invalid-result-boundary";
        let size = file.len().to_string();
        let body = build_multipart(
            boundary,
            &[
                ("name", "uploaded-one"),
                ("node_id", "n-1"),
                ("expected_size_bytes", &size),
                ("format", "qcow2"),
                ("expected_sha256", &digest),
            ],
            Some(("disk.qcow2", &file)),
            &[],
        );
        let (status, response) = send_multipart(
            state.clone(),
            "/v1/images/upload",
            Some(&token),
            Some("upload-csrf"),
            boundary,
            body,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{label}: {response}"
        );
        assert_eq!(response["code"], "INTERNAL_ERROR", "{label}: {response}");
        assert_eq!(count(&state, "images").await, 0, "{label}: no metadata row");
        let uploads = recording.uploads();
        assert_eq!(uploads.len(), 1, "{label}");
        let deletes = recording.deletes();
        assert_eq!(deletes.len(), 1, "{label}: cleanup must run");
        assert_eq!(deletes[0].image_id, uploads[0].spec.image_id, "{label}");
        assert_eq!(deletes[0].node_id, "n-1", "{label}");
        assert_eq!(
            recording.releases(),
            vec![uploads[0].spec.operation_id.clone()],
            "{label}: confirmed cleanup must release reservation"
        );
    }
}

#[tokio::test]
async fn upload_post_result_cleanup_releases_only_when_absence_is_confirmed() {
    for (label, mode, expected_release) in [
        ("deleted", DeleteMode::Success, true),
        ("absent", DeleteMode::CleanupAbsent, true),
        ("not-confirmed", DeleteMode::CleanupNotConfirmed, false),
        (
            "mismatched-identity",
            DeleteMode::CleanupMismatchedIdentity,
            false,
        ),
        ("mismatched-path", DeleteMode::CleanupMismatchedPath, false),
    ] {
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        recording
            .remove_node_on_upload
            .store(true, Ordering::SeqCst);
        *recording.delete_mode.lock().unwrap() = mode;
        let file = qcow2_bytes();
        let boundary = "cleanup-boundary";
        let body = standard_upload_body(boundary, "n-1", &file);
        let (status, response) = send_multipart(
            state.clone(),
            "/v1/images/upload",
            Some(&token),
            Some("upload-csrf"),
            boundary,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{label}: {response}");
        assert_eq!(response["code"], "NODE_NOT_FOUND", "{label}");
        assert_eq!(count(&state, "images").await, 0, "{label}");
        let uploads = recording.uploads();
        assert_eq!(uploads.len(), 1, "{label}");
        assert_eq!(recording.deletes().len(), 1, "{label}: cleanup attempted");
        let releases = recording.releases();
        if expected_release {
            assert_eq!(
                releases,
                vec![uploads[0].spec.operation_id.clone()],
                "{label}: confirmed cleanup releases"
            );
        } else {
            assert!(
                releases.is_empty(),
                "{label}: unconfirmed cleanup must retain reservation, got {releases:?}"
            );
        }
    }
}

#[tokio::test]
async fn upload_handler_early_error_reclaims_artifact_if_cp_published_anyway() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.upload_mode.lock().unwrap() = UploadMode::SuccessWithoutFinish;
    let file = qcow2_bytes();
    let boundary = "early-cleanup-boundary";
    let size = file.len().to_string();
    // A trailing field is refused after the file stream started; if the CP
    // nevertheless reports a published artifact, the upload guard's drop
    // monitor must reclaim it and release the upload reservation.
    let body = build_multipart(
        boundary,
        &[
            ("name", "uploaded-one"),
            ("node_id", "n-1"),
            ("expected_size_bytes", &size),
            ("format", "qcow2"),
        ],
        Some(("disk.qcow2", &file)),
        &[("late", "refused")],
    );
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert_eq!(count(&state, "images").await, 0);
    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1);
    let operation_id = uploads[0].spec.operation_id.clone();
    let mut deletes = Vec::new();
    let mut releases = Vec::new();
    for _ in 0..100 {
        deletes = recording.deletes();
        releases = recording.releases();
        if !deletes.is_empty() && !releases.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(deletes.len(), 1, "drop monitor must reclaim artifact");
    assert_eq!(deletes[0].image_id, uploads[0].spec.image_id);
    assert_eq!(releases, vec![operation_id]);
}

#[tokio::test]
async fn delete_invalid_cp_result_retains_deleting_claim_and_converges_by_replay() {
    for (label, mode) in [
        ("mismatched-identity", DeleteMode::CleanupMismatchedIdentity),
        ("mismatched-path", DeleteMode::CleanupMismatchedPath),
        (
            "removed-with-invalid-result",
            DeleteMode::RemovedWithInvalidResult,
        ),
    ] {
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        seed_image(
            &state,
            "img-bad-delete",
            "bad-delete",
            Some("/var/lib/chv/stord/images/img-bad-delete.qcow2"),
            Some("n-1"),
            "available",
            0,
        )
        .await;
        *recording.delete_mode.lock().unwrap() = mode;
        let (status, response) = send_json_with_headers(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-bad-delete"}"#,
            &[("idempotency-key", "delete-bad-result")],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{label}: {response}"
        );
        assert_eq!(response["code"], "INTERNAL_ERROR", "{label}: {response}");
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-bad-delete'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(
            stored_status, "deleting",
            "{label}: post-dispatch invalid result must never restore available"
        );
        let (operation_id, op_status): (String, String) = sqlx::query_as(
            "SELECT operation_id, status FROM operations \
             WHERE idempotency_key = 'image-delete:delete-bad-result'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(op_status, "Running", "{label}: durable claim must remain");
        let (phase, last_error): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, last_error FROM image_delete_recovery WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(phase, "dispatched", "{label}: recovery claim must remain");
        assert!(
            last_error.is_some(),
            "{label}: retry error must be recorded"
        );
        assert_eq!(
            count(&state, "audit_outbox WHERE payload LIKE '%image.delete%'").await,
            0,
            "{label}: failed finalize commits no delete audit"
        );

        // CP removed the artifact before returning the invalid result; the
        // idempotent replay must converge to `deleted` while never exposing
        // `available` with a missing artifact.
        *recording.delete_mode.lock().unwrap() = DeleteMode::Success;
        let (status, replay) = send_json_with_headers(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-bad-delete"}"#,
            &[("idempotency-key", "delete-bad-result")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {replay}");
        assert_eq!(replay["replayed"], true, "{label}: {replay}");
        assert_eq!(
            replay["operation_id"].as_str(),
            Some(operation_id.as_str()),
            "{label}"
        );
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-bad-delete'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "deleted", "{label}");
        let (op_status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(
            (op_status.as_str(), error_code.as_deref()),
            ("Succeeded", None),
            "{label}"
        );
        let (phase, deleted, existed): (String, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT phase, artifact_deleted, artifact_existed \
             FROM image_delete_recovery WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(
            (phase.as_str(), deleted, existed),
            ("completed", Some(1), Some(1)),
            "{label}"
        );
        let deletes = recording.deletes();
        assert!(deletes.len() >= 2, "{label}: recovery must re-drive delete");
        assert!(
            deletes
                .iter()
                .all(|delete| delete.operation_id == operation_id),
            "{label}: every re-drive must reuse the original operation id"
        );
    }
}

#[tokio::test]
async fn delete_revalidates_row_and_references_after_cp_call_and_keeps_durable_state() {
    for (label, interference, expected_status, expected_code) in [
        (
            "vm-reference-added",
            DeleteInterference::AddVmRef,
            StatusCode::CONFLICT,
            "IMAGE_IN_USE",
        ),
        (
            "row-renamed",
            DeleteInterference::ChangeDisplayName,
            StatusCode::CONFLICT,
            "CONFLICT",
        ),
    ] {
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        seed_image(
            &state,
            "img-race",
            "race-image",
            Some("/var/lib/chv/stord/images/img-race.qcow2"),
            Some("n-1"),
            "available",
            0,
        )
        .await;
        *recording.delete_interference.lock().unwrap() = Some(interference);
        let header_key = format!("delete-race-{label}");
        let (status, response) = send_json_with_headers(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-race"}"#,
            &[("idempotency-key", &header_key)],
        )
        .await;
        assert_eq!(status, expected_status, "{label}: {response}");
        assert_eq!(response["code"], expected_code, "{label}: {response}");
        assert_eq!(recording.deletes().len(), 1, "{label}");
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-race'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(
            stored_status, "deleting",
            "{label}: CP side effect already happened; never restore available"
        );
        let store_key = format!("image-delete:{header_key}");
        let (op_status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE idempotency_key = ?")
                .bind(store_key)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(
            (op_status.as_str(), error_code.as_deref()),
            ("Failed", Some("IMAGE_DELETE_NEEDS_ATTENTION")),
            "{label}: durable failure must be visible on the operation"
        );
        let phase: String = sqlx::query_scalar(
            "SELECT phase FROM image_delete_recovery WHERE image_id = 'img-race'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(phase, "needs_attention", "{label}");
        // Neither periodic nor startup recovery ever resurrects a row whose
        // artifact may already be gone.
        let _ = chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await;
        let _ = chv_webui_bff::handlers::images::recover_image_deletes_on_startup(&state).await;
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-race'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "deleting", "{label}");
        assert_eq!(
            count(&state, "audit_outbox WHERE payload LIKE '%image.delete%'").await,
            0
        );
    }
}

#[tokio::test]
async fn delete_ambiguous_cp_failure_retains_claim_and_redrives_same_operation_id() {
    for (label, mode, expected_status, expected_code) in [
        (
            "node-unavailable",
            DeleteMode::NodeUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            "NODE_UNAVAILABLE",
        ),
        (
            "outcome-unknown",
            DeleteMode::OutcomeUnknown,
            StatusCode::BAD_GATEWAY,
            "OUTCOME_UNKNOWN",
        ),
    ] {
        // Keyed: an immediate replay drives the stale durable claim with the
        // original operation id before replaying.
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        seed_image(
            &state,
            "img-keyed-ambig",
            "keyed-ambig",
            Some("/var/lib/chv/stord/images/img-keyed-ambig.qcow2"),
            Some("n-1"),
            "available",
            0,
        )
        .await;
        *recording.delete_mode.lock().unwrap() = mode;
        let (status, response) = send_json_with_headers(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-keyed-ambig"}"#,
            &[("idempotency-key", "ambig-key")],
        )
        .await;
        assert_eq!(status, expected_status, "{label}: {response}");
        assert_eq!(response["code"], expected_code, "{label}: {response}");
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-keyed-ambig'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "deleting", "{label}");
        let operation_id: String = sqlx::query_scalar(
            "SELECT operation_id FROM operations \
             WHERE idempotency_key = 'image-delete:ambig-key' AND status = 'Running'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        let (phase, lease): (String, i64) = sqlx::query_as(
            "SELECT phase, lease_unix_ms FROM image_delete_recovery WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(phase, "dispatched", "{label}");
        assert!(
            lease <= chv_common::now_unix_ms(),
            "{label}: retryable failure must be immediately eligible"
        );
        assert_eq!(recording.deletes().len(), 1, "{label}");
        assert_eq!(recording.deletes()[0].operation_id, operation_id);

        *recording.delete_mode.lock().unwrap() = DeleteMode::Success;
        let (status, replay) = send_json_with_headers(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-keyed-ambig"}"#,
            &[("idempotency-key", "ambig-key")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {replay}");
        assert_eq!(replay["replayed"], true, "{label}: {replay}");
        assert_eq!(replay["operation_id"].as_str(), Some(operation_id.as_str()));
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-keyed-ambig'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "deleted", "{label}");
        let deletes = recording.deletes();
        assert!(deletes.len() >= 2, "{label}");
        assert!(deletes.iter().all(|d| d.operation_id == operation_id));

        // Unkeyed: durable recovery re-drives the idempotent CP delete and
        // finalizes metadata by itself.
        let (state, recording) = build_env().await;
        let token = seed_operator(&state).await;
        seed_node(&state, "n-1").await;
        seed_image(
            &state,
            "img-unkeyed-ambig",
            "unkeyed-ambig",
            Some("/var/lib/chv/stord/images/img-unkeyed-ambig.qcow2"),
            Some("n-1"),
            "available",
            0,
        )
        .await;
        *recording.delete_mode.lock().unwrap() = mode;
        let (status, response) = send_json(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-unkeyed-ambig"}"#,
        )
        .await;
        assert_eq!(status, expected_status, "{label} unkeyed: {response}");
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-unkeyed-ambig'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "deleting", "{label} unkeyed");
        let operation_id: String = sqlx::query_scalar(
            "SELECT operation_id FROM image_delete_recovery WHERE image_id = 'img-unkeyed-ambig'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        *recording.delete_mode.lock().unwrap() = DeleteMode::Success;
        let processed = chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await;
        assert_eq!(processed, 1, "{label} unkeyed");
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-unkeyed-ambig'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(stored_status, "deleted", "{label} unkeyed");
        let phase: String =
            sqlx::query_scalar("SELECT phase FROM image_delete_recovery WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(phase, "completed", "{label} unkeyed");
        let deletes = recording.deletes();
        assert_eq!(deletes.len(), 2, "{label} unkeyed");
        assert!(deletes.iter().all(|d| d.operation_id == operation_id));
    }
}

#[tokio::test]
async fn delete_crash_recovery_startup_handles_claimed_dispatched_and_finalize_pending() {
    // 1. Crash after durable claim commit, before any CP dispatch: safe
    // rollback restores `available` and removes the keyed claim.
    let (state, recording) = build_env().await;
    seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-claimed",
        "claimed",
        Some("/var/lib/chv/stord/images/img-claimed.qcow2"),
        Some("n-1"),
        "deleting",
        0,
    )
    .await;
    let future = chv_common::now_unix_ms() + 600_000;
    seed_delete_recovery_state(
        &state,
        "op-claimed",
        Some("claimed-key"),
        "img-claimed",
        "n-1",
        "/var/lib/chv/stord/images/img-claimed.qcow2",
        "claimed",
        "available",
        "claimed",
        future,
        None,
        None,
        None,
        None,
    )
    .await;
    let processed = chv_webui_bff::handlers::images::recover_image_deletes_on_startup(&state).await;
    assert_eq!(processed, 1);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-claimed'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "available");
    assert_eq!(
        count(
            &state,
            "operations WHERE idempotency_key = 'image-delete:claimed-key'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &state,
            "image_delete_recovery WHERE operation_id = 'op-claimed'"
        )
        .await,
        0
    );
    assert!(recording.deletes().is_empty());

    // 2. Crash after CP dispatch (fresh lease means only startup recovery may
    // process it): re-drive idempotent CP delete with the original operation
    // id, then finalize metadata and the keyed operation.
    let (state, recording) = build_env().await;
    seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-dispatched",
        "dispatched",
        Some("/var/lib/chv/stord/images/img-dispatched.qcow2"),
        Some("n-1"),
        "deleting",
        0,
    )
    .await;
    seed_delete_recovery_state(
        &state,
        "op-dispatched",
        Some("dispatched-key"),
        "img-dispatched",
        "n-1",
        "/var/lib/chv/stord/images/img-dispatched.qcow2",
        "dispatched",
        "available",
        "dispatched",
        future,
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await,
        0,
        "fresh lease is not stale for the periodic sweep"
    );
    let processed = chv_webui_bff::handlers::images::recover_image_deletes_on_startup(&state).await;
    assert_eq!(processed, 1);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-dispatched'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "deleted");
    let (op_status, error_code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations \
         WHERE idempotency_key = 'image-delete:dispatched-key'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (op_status.as_str(), error_code.as_deref()),
        ("Succeeded", None)
    );
    let deletes = recording.deletes();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].operation_id, "op-dispatched");
    let phase: String = sqlx::query_scalar(
        "SELECT phase FROM image_delete_recovery WHERE operation_id = 'op-dispatched'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "completed");

    // 3. Crash after CP confirmed artifact removal but before metadata
    // finalize: startup finalizes without re-calling CP.
    let (state, recording) = build_env().await;
    seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-finalize",
        "finalize",
        Some("/var/lib/chv/stord/images/img-finalize.qcow2"),
        Some("n-1"),
        "deleting",
        0,
    )
    .await;
    seed_delete_recovery_state(
        &state,
        "op-finalize",
        Some("finalize-key"),
        "img-finalize",
        "n-1",
        "/var/lib/chv/stord/images/img-finalize.qcow2",
        "finalize",
        "available",
        "finalize_pending",
        future,
        Some(true),
        Some(true),
        Some(false),
        Some("/var/lib/chv/stord/images/img-finalize.qcow2"),
    )
    .await;
    let processed = chv_webui_bff::handlers::images::recover_image_deletes_on_startup(&state).await;
    assert_eq!(processed, 1);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-finalize'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "deleted");
    assert!(
        recording.deletes().is_empty(),
        "finalize_pending already observed artifact removal; no second CP call"
    );
    let op_status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE idempotency_key = 'image-delete:finalize-key'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(op_status, "Succeeded");
    // Recovered finalize commits system-attributed audit evidence atomically
    // with the mutation, preserving the original operation id and requester.
    let outbox = audit_outbox_payloads(&state).await;
    assert_eq!(
        outbox.len(),
        1,
        "recovered finalize must enqueue one audit row"
    );
    let audit = &outbox[0];
    assert_eq!(audit["action"], "image.delete");
    assert_eq!(audit["method"], "POST");
    assert_eq!(audit["path"], "/v1/images/delete");
    assert_eq!(audit["actor_id"], "system:image-delete-recovery");
    assert_eq!(audit["actor_username"], "u-op");
    assert_eq!(audit["actor_role"], "system");
    assert_eq!(audit["resource_kind"], "image");
    assert_eq!(audit["resource_id"], "img-finalize");
    assert_eq!(audit["outcome"], "success");
    assert_eq!(audit["status_code"], 200);
    assert_eq!(audit["operation_id"], "op-finalize");
    let metadata: serde_json::Value =
        serde_json::from_str(audit["metadata"].as_str().expect("metadata string")).unwrap();
    assert_eq!(metadata["auth_source"], "system_recovery");
    assert_eq!(metadata["requested_by"], "u-op");
}

#[tokio::test]
async fn delete_replay_recovers_expired_claim_before_reporting_in_progress() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-stale-replay",
        "stale-replay",
        Some("/var/lib/chv/stord/images/img-stale-replay.qcow2"),
        Some("n-1"),
        "deleting",
        0,
    )
    .await;
    seed_delete_recovery_state(
        &state,
        "op-stale-replay",
        Some("stale-replay"),
        "img-stale-replay",
        "n-1",
        "/var/lib/chv/stord/images/img-stale-replay.qcow2",
        "stale-replay",
        "available",
        "dispatched",
        0,
        None,
        None,
        None,
        None,
    )
    .await;
    let (status, response) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-stale-replay"}"#,
        &[("idempotency-key", "stale-replay")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["replayed"], true);
    assert_eq!(response["operation_id"], "op-stale-replay");
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-stale-replay'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "deleted");
    let deletes = recording.deletes();
    assert!(deletes.len() >= 2);
    assert!(deletes
        .iter()
        .all(|delete| delete.operation_id == "op-stale-replay"));
}

#[tokio::test]
async fn vm_and_template_creation_refuse_deleted_or_deleting_images_inside_tx() {
    let (state, _recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-deleted",
        "deleted-image",
        Some("/tmp/deleted.qcow2"),
        Some("n-1"),
        "deleted",
        0,
    )
    .await;
    seed_image(
        &state,
        "img-deleting",
        "deleting-image",
        Some("/var/lib/chv/stord/images/img-deleting.qcow2"),
        Some("n-1"),
        "deleting",
        0,
    )
    .await;

    for (label, image_ref, expected_code) in [
        ("deleted", "img-deleted", "IMAGE_NOT_FOUND"),
        ("deleting", "img-deleting", "IMAGE_DELETE_IN_PROGRESS"),
    ] {
        let (status, response) = send_json(
            state.clone(),
            "/v1/vms/create",
            &token,
            &format!(r#"{{"name":"vm-{label}","image_ref":"{image_ref}","node_id":"n-1"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{label}: {response}");
        assert_eq!(response["code"], expected_code, "{label}: {response}");
        assert_eq!(count(&state, "vms").await, 0, "{label}");
    }
    assert_eq!(count(&state, "placement_decisions").await, 0);

    for (template_id, image_id) in [
        ("tpl-deleted-img", "img-deleted"),
        ("tpl-deleting-img", "img-deleting"),
    ] {
        sqlx::query(
            "INSERT INTO vm_templates \
             (template_id, name, cpu_count, memory_bytes, disk_size_bytes, image_id) \
             VALUES (?, ?, 1, 536870912, 10737418240, ?)",
        )
        .bind(template_id)
        .bind(template_id)
        .bind(image_id)
        .execute(&state.pool)
        .await
        .expect("seed template");
        let expected = if image_id == "img-deleted" {
            "IMAGE_NOT_FOUND"
        } else {
            "IMAGE_DELETE_IN_PROGRESS"
        };
        let (status, response) = send_json(
            state.clone(),
            &format!("/v1/vm-templates/{template_id}/clone"),
            &token,
            r#"{"name":"inst-refused","node_id":"n-1"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{template_id}: {response}");
        assert_eq!(response["code"], expected, "{template_id}: {response}");
    }

    let (status, response) = send_json(
        state.clone(),
        "/v1/vm-templates",
        &token,
        r#"{"name":"tpl-new","vcpu":1,"memory_mb":512,"image_id":"img-deleting"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "IMAGE_DELETE_IN_PROGRESS");
    let template_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM vm_templates WHERE name = 'tpl-new'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(template_count, 0);
    assert_eq!(count(&state, "vms").await, 0);
}

#[allow(clippy::too_many_arguments)]
async fn upload_with_key(
    state: AppState,
    token: &str,
    boundary: &str,
    key: &str,
    name: &str,
    node_id: &str,
    file: &[u8],
    form_key: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let size = file.len().to_string();
    let mut fields: Vec<(&str, &str)> = vec![
        ("name", name),
        ("node_id", node_id),
        ("expected_size_bytes", &size),
        ("format", "qcow2"),
    ];
    if let Some(form_key) = form_key {
        fields.push(("idempotency_key", form_key));
    }
    let body = build_multipart(boundary, &fields, Some(("disk.qcow2", file)), &[]);
    send_multipart_with_headers(
        state,
        "/v1/images/upload",
        Some(token),
        Some("upload-csrf"),
        boundary,
        body,
        &[("idempotency-key", key)],
    )
    .await
}

#[tokio::test]
async fn upload_idempotency_key_replays_conflicts_and_reclaims_loser_artifact() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let file = qcow2_bytes();

    let (status, first) = upload_with_key(
        state.clone(),
        &token,
        "idem-upload",
        "upload-1",
        "uploaded-one",
        "n-1",
        &file,
        Some("upload-1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["replayed"], false);
    assert_eq!(first["idempotency_key"], "upload-1");
    let image_id = first["image_id"].as_str().unwrap().to_string();
    let operation_id = first["operation_id"].as_str().unwrap().to_string();

    let (status, replay) = upload_with_key(
        state.clone(),
        &token,
        "idem-upload",
        "upload-1",
        "uploaded-one",
        "n-1",
        &file,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["image_id"], image_id);
    assert_eq!(replay["operation_id"], operation_id);
    assert_eq!(replay["checksum"], first["checksum"]);
    assert_eq!(recording.uploads().len(), 1, "replay must not re-upload");
    assert_eq!(count(&state, "images").await, 1);
    let (op_type, op_status): (String, String) = sqlx::query_as(
        "SELECT operation_type, status FROM operations WHERE idempotency_key = 'image-upload:upload-1'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (op_type.as_str(), op_status.as_str()),
        ("ImageUpload", "Succeeded")
    );

    let (status, conflict) = upload_with_key(
        state.clone(),
        &token,
        "idem-upload",
        "upload-1",
        "different-name",
        "n-1",
        &file,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["code"], "IDEMPOTENCY_CONFLICT");
    assert_eq!(recording.uploads().len(), 1);
    assert_eq!(count(&state, "images").await, 1);

    let (status, disagree) = upload_with_key(
        state.clone(),
        &token,
        "idem-upload",
        "upload-1",
        "uploaded-one",
        "n-1",
        &file,
        Some("upload-2"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{disagree}");
    assert_eq!(disagree["code"], "BAD_REQUEST");
    assert_eq!(recording.uploads().len(), 1);

    let (status, bad_key) = upload_with_key(
        state.clone(),
        &token,
        "idem-upload",
        "../escape",
        "uploaded-one",
        "n-1",
        &file,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_key}");
    assert_eq!(recording.uploads().len(), 1);

    // Concurrent identical requests with one key: both may stream, but only
    // one commits metadata; the loser reclaims its own node artifact, releases
    // its reservation, and replays the winner's response.
    let file2 = qcow2_bytes();
    let (first_join, second_join) = tokio::join!(
        upload_with_key(
            state.clone(),
            &token,
            "idem-concurrent",
            "upload-concurrent",
            "uploaded-concurrent",
            "n-1",
            &file2,
            None,
        ),
        upload_with_key(
            state.clone(),
            &token,
            "idem-concurrent",
            "upload-concurrent",
            "uploaded-concurrent",
            "n-1",
            &file2,
            None,
        )
    );
    assert_eq!(first_join.0, StatusCode::OK, "{}", first_join.1);
    assert_eq!(second_join.0, StatusCode::OK, "{}", second_join.1);
    assert_eq!(first_join.1["image_id"], second_join.1["image_id"]);
    let replay_flags = [
        first_join.1["replayed"].as_bool().unwrap(),
        second_join.1["replayed"].as_bool().unwrap(),
    ];
    assert_eq!(replay_flags.iter().filter(|flag| **flag).count(), 1);
    assert_eq!(recording.uploads().len(), 3);
    assert_eq!(recording.deletes().len(), 1, "loser artifact reclaimed");
    assert_eq!(recording.deletes()[0].node_id, "n-1");
    assert_eq!(
        recording.releases().len(),
        3,
        "winner + loser release once each"
    );
    assert_eq!(count(&state, "images").await, 2);

    // Once the image is deleted, replaying the original upload key is a
    // conflict rather than resurrecting or reporting stale metadata.
    let (status, deleted) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        &format!(r#"{{"image_id":"{image_id}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (status, gone) = upload_with_key(
        state.clone(),
        &token,
        "idem-upload",
        "upload-1",
        "uploaded-one",
        "n-1",
        &file,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{gone}");
    assert_eq!(gone["code"], "IDEMPOTENCY_CONFLICT");
}

#[tokio::test]
async fn seeded_running_or_failed_image_operations_report_conflict_metadata() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-idem",
        "idem-image",
        Some("/var/lib/chv/stord/images/img-idem.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;
    let file = qcow2_bytes();
    let upload_fingerprint = {
        use sha2::Digest as _;
        fn push(hasher: &mut Sha256, value: &str) {
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        }
        let mut hasher = Sha256::new();
        push(&mut hasher, "image-upload-v1");
        push(&mut hasher, "uploaded-one");
        push(&mut hasher, "n-1");
        push(&mut hasher, &file.len().to_string());
        push(&mut hasher, "qcow2");
        push(&mut hasher, "");
        push(&mut hasher, "");
        push(&mut hasher, "");
        format!("sha256:{}", hex::encode(hasher.finalize()))
    };
    for (key, status) in [
        ("image-upload:active", "Running"),
        ("image-upload:failed", "Failed"),
        ("image-delete:active", "Running"),
        ("image-delete:failed", "Failed"),
    ] {
        let operation_id = format!("op-{}", key.replace(':', "-"));
        let op_type = if key.starts_with("image-upload:") {
            "ImageUpload"
        } else {
            "ImageDelete"
        };
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, correlation_id) \
             VALUES (?, ?, 'image', ?, ?, ?, 'u-op', ?)",
        )
        .bind(&operation_id)
        .bind(key)
        .bind(if op_type == "ImageDelete" {
            Some("img-idem")
        } else {
            Some("img-stale")
        })
        .bind(op_type)
        .bind(status)
        .bind(if op_type == "ImageDelete" {
            "img-idem".to_string()
        } else {
            upload_fingerprint.clone()
        })
        .execute(&state.pool)
        .await
        .expect("seed operation row");
    }
    for (key, expected_code) in [
        ("active", "IDEMPOTENCY_IN_PROGRESS"),
        ("failed", "IDEMPOTENCY_CONFLICT"),
    ] {
        let (status, response) = upload_with_key(
            state.clone(),
            &token,
            "seed-upload",
            key,
            "uploaded-one",
            "n-1",
            &file,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {response}");
        assert_eq!(response["code"], expected_code, "{key}: {response}");
    }
    for (key, expected_code) in [
        ("active", "IDEMPOTENCY_IN_PROGRESS"),
        ("failed", "IDEMPOTENCY_CONFLICT"),
    ] {
        let (status, response) = send_json_with_headers(
            state.clone(),
            "/v1/images/delete",
            &token,
            r#"{"image_id":"img-idem"}"#,
            &[("idempotency-key", key)],
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {response}");
        assert_eq!(response["code"], expected_code, "{key}: {response}");
    }
    assert!(recording.uploads().is_empty());
    assert!(recording.deletes().is_empty());
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-idem'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "available");
}

#[tokio::test]
async fn delete_idempotency_key_replays_and_conflicts_without_repeat_reclaim() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    for image_id in ["img-idem-del", "img-idem-other"] {
        seed_image(
            &state,
            image_id,
            image_id,
            Some(&format!("/var/lib/chv/stord/images/{image_id}.qcow2")),
            Some("n-1"),
            "available",
            0,
        )
        .await;
    }

    let (status, first) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-idem-del"}"#,
        &[("idempotency-key", "delete-1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["replayed"], false);
    assert_eq!(first["idempotency_key"], "delete-1");
    let operation_id = first["operation_id"].as_str().unwrap().to_string();
    assert_eq!(recording.deletes().len(), 1);

    let (status, replay) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-idem-del"}"#,
        &[("idempotency-key", "delete-1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["deleted"], true);
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["artifact_replayed"], true);
    assert_eq!(replay["artifact_deleted"], true);
    assert_eq!(replay["artifact_existed"], true);
    assert_eq!(replay["operation_id"], operation_id);
    let deletes = recording.deletes();
    assert_eq!(deletes.len(), 2);
    assert_eq!(deletes[0].operation_id, operation_id);
    assert_eq!(
        deletes[1].operation_id, operation_id,
        "replay reuses CP operation id"
    );
    assert_eq!(deletes[1].image_id, "img-idem-del");

    let (status, conflict) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-idem-other"}"#,
        &[("idempotency-key", "delete-1")],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["code"], "IDEMPOTENCY_CONFLICT");
    assert_eq!(recording.deletes().len(), 2);
    let other_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-idem-other'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(other_status, "available");

    // The JSON body field is also accepted and namespaced per operation kind.
    let (status, field) = send_json(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-idem-other","idempotency_key":"delete-field"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{field}");
    assert_eq!(field["idempotency_key"], "delete-field");
    let (op_type, op_status): (String, String) = sqlx::query_as(
        "SELECT operation_type, status FROM operations WHERE idempotency_key = 'image-delete:delete-field'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (op_type.as_str(), op_status.as_str()),
        ("ImageDelete", "Succeeded")
    );
}

#[tokio::test]
async fn delete_failure_rolls_back_claim_and_allows_same_key_retry() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-retry",
        "retry-image",
        Some("/var/lib/chv/stord/images/img-retry.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;
    *recording.delete_mode.lock().unwrap() = DeleteMode::FeatureUnavailable;
    let (status, response) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-retry"}"#,
        &[("idempotency-key", "delete-retry")],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-retry'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "available");
    let claim_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'image-delete:delete-retry'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        claim_rows, 0,
        "failed delete must release durable key claim"
    );

    *recording.delete_mode.lock().unwrap() = DeleteMode::Success;
    let (status, response) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-retry"}"#,
        &[("idempotency-key", "delete-retry")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["replayed"], false);
}

#[tokio::test]
async fn delete_local_backend_422_rolls_back_fresh_claim_and_marks_recovered_dispatched_needs_attention(
) {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-local-422",
        "local-422-image",
        Some("/var/lib/chv/stord/images/img-local-422.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;
    *recording.delete_mode.lock().unwrap() = DeleteMode::LocalBackendRequired;
    let (status, response) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-local-422"}"#,
        &[("idempotency-key", "delete-local-422")],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert_eq!(response["code"], "IMAGE_LOCAL_BACKEND_REQUIRED");
    assert_eq!(recording.deletes().len(), 1);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-local-422'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "available");
    assert_eq!(
        count(
            &state,
            "operations WHERE idempotency_key = 'image-delete:delete-local-422'"
        )
        .await,
        0,
        "422 pre-side-effect refusal must release the keyed delete claim"
    );
    assert_eq!(
        count(
            &state,
            "image_delete_recovery WHERE image_id = 'img-local-422'"
        )
        .await,
        0
    );

    *recording.delete_mode.lock().unwrap() = DeleteMode::Success;
    let (status, response) = send_json_with_headers(
        state.clone(),
        "/v1/images/delete",
        &token,
        r#"{"image_id":"img-local-422"}"#,
        &[("idempotency-key", "delete-local-422")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["replayed"], false);

    // Crash-recovered `dispatched` claim: a 422 on redrive only proves the
    // redrive hit preflight, not that the original dispatched attempt did not
    // already delete the artifact. Preserve durable truth with needs_attention
    // instead of resurrecting the image to available or retrying forever.
    let (state, recording) = build_env().await;
    seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-dispatched-422",
        "dispatched-422",
        Some("/var/lib/chv/stord/images/img-dispatched-422.qcow2"),
        Some("n-1"),
        "deleting",
        0,
    )
    .await;
    seed_delete_recovery_state(
        &state,
        "op-dispatched-422",
        Some("dispatched-local-422"),
        "img-dispatched-422",
        "n-1",
        "/var/lib/chv/stord/images/img-dispatched-422.qcow2",
        "dispatched-422",
        "available",
        "dispatched",
        0,
        None,
        None,
        None,
        None,
    )
    .await;
    *recording.delete_mode.lock().unwrap() = DeleteMode::LocalBackendRequired;
    let processed = chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await;
    assert_eq!(processed, 1);
    assert_eq!(recording.deletes().len(), 1);
    assert_eq!(recording.deletes()[0].operation_id, "op-dispatched-422");
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-dispatched-422'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        stored_status, "deleting",
        "recovered dispatched 422 must not resurrect a possibly-deleted image"
    );
    let (phase, last_error): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, last_error FROM image_delete_recovery WHERE operation_id = 'op-dispatched-422'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "needs_attention");
    assert!(
        last_error
            .as_deref()
            .is_some_and(|error| error.contains("IMAGE_LOCAL_BACKEND_REQUIRED")),
        "needs_attention must retain the 422 refusal: {last_error:?}"
    );
    let (op_status, op_error_code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-dispatched-422'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(op_status, "Failed");
    assert_eq!(
        op_error_code.as_deref(),
        Some("IMAGE_DELETE_NEEDS_ATTENTION")
    );
    assert_eq!(
        count(
            &state,
            "operations WHERE idempotency_key = 'image-delete:dispatched-local-422'"
        )
        .await,
        1,
        "durable delete claim must remain for operator reconciliation"
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await,
        0,
        "needs_attention 422 claim must not be retried forever"
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_image_deletes_on_startup(&state).await,
        0
    );
    assert_eq!(recording.deletes().len(), 1);
}

#[tokio::test]
async fn upload_cancellation_after_cp_success_cleans_artifact_and_releases_reservation() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *recording.upload_gate.lock().unwrap() = Some(gate.clone());
    let file = qcow2_bytes();
    let boundary = "cancel-post-cp-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/images/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("x-csrf-token", "upload-csrf")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    let request_task = tokio::spawn(async move { app.oneshot(req).await });
    for _ in 0..200 {
        let uploads = recording.uploads();
        if uploads.first().is_some_and(|upload| upload.completed)
            && recording.upload_gate_reached.load(Ordering::SeqCst)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1);
    assert!(
        uploads[0].completed,
        "CP upload must have received Finish before cancellation"
    );
    let operation_id = uploads[0].spec.operation_id.clone();
    let image_id = uploads[0].spec.image_id.clone();

    // Cancel the HTTP future after the CP has accepted the full artifact but
    // before the BFF metadata transaction commits.
    request_task.abort();
    let _ = request_task.await;
    gate.notify_one();

    let mut deletes = Vec::new();
    let mut releases = Vec::new();
    for _ in 0..200 {
        deletes = recording.deletes();
        releases = recording.releases();
        if !deletes.is_empty() && !releases.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(deletes.len(), 1, "cancellation guard must reclaim artifact");
    assert_eq!(deletes[0].image_id, image_id);
    assert_eq!(deletes[0].node_id, "n-1");
    assert_eq!(deletes[0].operation_id, operation_id);
    assert_eq!(releases, vec![operation_id.clone()]);
    assert_eq!(count(&state, "images").await, 0);
    let (phase, stored_image, stored_node): (String, String, String) = sqlx::query_as(
        "SELECT phase, image_id, node_id FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "released");
    assert_eq!(stored_image, image_id);
    assert_eq!(stored_node, "n-1");
}

#[tokio::test]
async fn upload_release_failure_is_durable_and_retried_by_recovery() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    *recording.release_failures.lock().unwrap() = 1;
    let file = qcow2_bytes();
    let boundary = "release-failure-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);
    let (status, response) = send_multipart(
        state.clone(),
        "/v1/images/upload",
        Some(&token),
        Some("upload-csrf"),
        boundary,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let operation_id = response["operation_id"].as_str().unwrap().to_string();
    assert_eq!(count(&state, "images").await, 1);
    assert_eq!(recording.releases(), vec![operation_id.clone()]);
    let (phase, last_error): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, last_error FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        phase, "committed",
        "failed release must be durably recorded, not only logged"
    );
    assert!(last_error.is_some());

    let processed = chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await;
    assert_eq!(processed, 1);
    assert_eq!(
        recording.releases(),
        vec![operation_id.clone(), operation_id.clone()]
    );
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM image_upload_recovery WHERE operation_id = ?")
            .bind(&operation_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(phase, "released");
    let stored_status: String = sqlx::query_scalar("SELECT status FROM images WHERE image_id = ?")
        .bind(response["image_id"].as_str().unwrap())
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(stored_status, "available");
}

#[tokio::test]
async fn upload_recovery_lease_expiry_reconciles_crashed_upload_operation_state() {
    let (state, recording) = build_env().await;
    chv_webui_bff::handlers::images::ensure_image_recovery_schema(&state.pool)
        .await
        .unwrap();
    let now = chv_common::now_unix_ms();
    let future = now + 600_000;
    for (operation_id, image_id, phase, lease) in [
        ("op-stale-upload", "img-stale-upload", "uploading", future),
        (
            "op-committed-upload",
            "img-committed-upload",
            "committed",
            future,
        ),
    ] {
        sqlx::query(
            "INSERT INTO image_upload_recovery \
             (operation_id, image_id, node_id, idempotency_store_key, requested_by, \
              expected_size_bytes, phase, last_error, lease_unix_ms, created_unix_ms, \
              updated_unix_ms) \
             VALUES (?, ?, 'n-1', NULL, 'u-op', 32, ?, NULL, ?, ?, ?)",
        )
        .bind(operation_id)
        .bind(image_id)
        .bind(phase)
        .bind(lease)
        .bind(now)
        .bind(now)
        .execute(&state.pool)
        .await
        .unwrap();
    }
    // Fresh leases are not eligible for the periodic stale sweep.
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await,
        0
    );
    assert!(recording.deletes().is_empty());
    assert!(recording.releases().is_empty());

    // Expire the leases: the uploading row must reclaim+release with its
    // original operation id; the committed row only retries release.
    sqlx::query("UPDATE image_upload_recovery SET lease_unix_ms = 0")
        .execute(&state.pool)
        .await
        .unwrap();
    let processed = chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await;
    assert_eq!(processed, 2);
    let deletes = recording.deletes();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].image_id, "img-stale-upload");
    assert_eq!(deletes[0].operation_id, "op-stale-upload");
    let mut releases = recording.releases();
    releases.sort();
    assert_eq!(releases, vec!["op-committed-upload", "op-stale-upload"]);
    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM image_upload_recovery WHERE phase != 'released'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn startup_recovery_skips_live_upload_request_until_terminal() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *recording.upload_gate.lock().unwrap() = Some(gate.clone());
    let file = qcow2_bytes();
    let boundary = "startup-live-upload-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/images/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("x-csrf-token", "upload-csrf")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    let request_task = tokio::spawn(async move { app.oneshot(req).await });
    for _ in 0..200 {
        if recording.upload_gate_reached.load(Ordering::SeqCst) && !recording.uploads().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(recording.upload_gate_reached.load(Ordering::SeqCst));
    let operation_id = recording.uploads()[0].spec.operation_id.clone();

    // Simulate startup recovery running while the in-process HTTP request is
    // still live. The active registration must prevent adoption/cleanup even
    // though startup recovery normally processes fresh rows.
    let processed = chv_webui_bff::handlers::images::recover_image_uploads_on_startup(&state).await;
    assert_eq!(
        processed, 0,
        "live upload must not be adopted by startup recovery"
    );
    assert!(recording.deletes().is_empty());
    assert!(recording.releases().is_empty());
    let (phase, owner): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, lease_owner FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(phase, "uploading");
    assert!(owner.is_some());

    gate.notify_one();
    let response = request_task.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(count(&state, "images").await, 1);
    assert_eq!(recording.releases(), vec![operation_id.clone()]);
    let (phase, owner): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, lease_owner FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!((phase.as_str(), owner.as_deref()), ("released", None));
}

#[tokio::test]
async fn startup_recovery_skips_live_delete_request_and_preserves_owner() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    seed_image(
        &state,
        "img-live-delete",
        "live-delete",
        Some("/var/lib/chv/stord/images/img-live-delete.qcow2"),
        Some("n-1"),
        "available",
        0,
    )
    .await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *recording.delete_gate.lock().unwrap() = Some(gate.clone());
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/images/delete")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("idempotency-key", "delete-live-startup")
        .body(Body::from(r#"{"image_id":"img-live-delete"}"#))
        .unwrap();
    let request_task = tokio::spawn(async move { app.oneshot(req).await });
    for _ in 0..200 {
        if recording.delete_gate_reached.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(recording.delete_gate_reached.load(Ordering::SeqCst));
    let (operation_id, phase, owner, generation): (String, String, Option<String>, i64) =
        sqlx::query_as(
            "SELECT operation_id, phase, lease_owner, lease_generation \
             FROM image_delete_recovery WHERE image_id = 'img-live-delete'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(phase, "dispatched");
    assert!(owner.is_some());

    let processed = chv_webui_bff::handlers::images::recover_image_deletes_on_startup(&state).await;
    assert_eq!(
        processed, 0,
        "live delete must not be adopted by startup recovery"
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await,
        0
    );
    let (phase_after, owner_after, generation_after): (String, Option<String>, i64) =
        sqlx::query_as(
            "SELECT phase, lease_owner, lease_generation \
             FROM image_delete_recovery WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        (phase_after, owner_after, generation_after),
        (phase, owner, generation)
    );
    assert_eq!(recording.deletes().len(), 1);

    gate.notify_one();
    let response = request_task.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let stored_status: String =
        sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-live-delete'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_status, "deleted");
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM image_delete_recovery WHERE operation_id = ?")
            .bind(&operation_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(phase, "completed");
    assert_eq!(recording.deletes().len(), 1);
}

#[tokio::test]
async fn upload_cancellation_lease_expiry_race_cannot_cleanup_before_task_terminates() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *recording.upload_gate.lock().unwrap() = Some(gate.clone());
    let file = qcow2_bytes();
    let boundary = "cancel-lease-race-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/images/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("x-csrf-token", "upload-csrf")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    let request_task = tokio::spawn(async move { app.oneshot(req).await });
    for _ in 0..200 {
        if recording.upload_gate_reached.load(Ordering::SeqCst)
            && recording
                .uploads()
                .first()
                .is_some_and(|upload| upload.completed)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let uploads = recording.uploads();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].completed);
    let operation_id = uploads[0].spec.operation_id.clone();
    let image_id = uploads[0].spec.image_id.clone();

    // Cancel the handler while the spawned upload task is still resolving.
    // Then simulate the durable lease expiring before the task returns.
    request_task.abort();
    let _ = request_task.await;
    sqlx::query("UPDATE image_upload_recovery SET lease_unix_ms = 0 WHERE operation_id = ?")
        .bind(&operation_id)
        .execute(&state.pool)
        .await
        .unwrap();
    let processed = chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await;
    assert_eq!(
        processed, 0,
        "recovery must not reclaim while the cancelled upload task can still publish"
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_image_uploads_on_startup(&state).await,
        0
    );
    assert!(
        recording.deletes().is_empty(),
        "cleanup must not confirm absence while the live upload task can publish"
    );
    assert!(recording.releases().is_empty());

    // Let the upload task resolve: the guard monitor must reclaim and release
    // exactly once, leaving no orphan artifact, reservation, or active row.
    gate.notify_one();
    let mut deletes = Vec::new();
    let mut releases = Vec::new();
    for _ in 0..200 {
        deletes = recording.deletes();
        releases = recording.releases();
        if !deletes.is_empty() && !releases.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        deletes.len(),
        1,
        "cancelled upload artifact must be reclaimed"
    );
    assert_eq!(deletes[0].image_id, image_id);
    assert_eq!(deletes[0].operation_id, operation_id);
    assert_eq!(releases, vec![operation_id.clone()]);
    assert_eq!(count(&state, "images").await, 0);
    let (phase, owner, generation): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT phase, lease_owner, lease_generation \
         FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (phase.as_str(), owner.as_deref(), generation),
        ("released", None, 0)
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await,
        0,
        "terminal release must not be replayed"
    );
    assert_eq!(recording.deletes().len(), 1);
    assert_eq!(recording.releases().len(), 1);
}

#[tokio::test]
async fn cancelled_handler_after_metadata_commit_releases_without_deleting_artifact() {
    let (state, recording) = build_env().await;
    let token = seed_operator(&state).await;
    seed_node(&state, "n-1").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *recording.upload_gate.lock().unwrap() = Some(gate.clone());
    let file = qcow2_bytes();
    let boundary = "cancel-committed-phase-boundary";
    let body = standard_upload_body(boundary, "n-1", &file);
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/images/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("x-csrf-token", "upload-csrf")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    let request_task = tokio::spawn(async move { app.oneshot(req).await });
    for _ in 0..200 {
        if recording.upload_gate_reached.load(Ordering::SeqCst) && !recording.uploads().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let operation_id = recording.uploads()[0].spec.operation_id.clone();

    // Force the durable phase to `committed` (the state achieved inside the
    // metadata transaction) and cancel the handler while the spawned upload
    // task is still resolving. The guard must observe the durable phase and
    // release the reservation without deleting the committed artifact.
    sqlx::query("UPDATE image_upload_recovery SET phase = 'committed' WHERE operation_id = ?")
        .bind(&operation_id)
        .execute(&state.pool)
        .await
        .unwrap();
    request_task.abort();
    let _ = request_task.await;
    gate.notify_one();
    let mut releases = Vec::new();
    for _ in 0..200 {
        releases = recording.releases();
        if !releases.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        recording.deletes().is_empty(),
        "committed image artifact must never be reclaimed by cancellation"
    );
    assert_eq!(releases, vec![operation_id.clone()]);
    let (phase, owner): (String, Option<String>) = sqlx::query_as(
        "SELECT phase, lease_owner FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!((phase.as_str(), owner.as_deref()), ("released", None));
}

#[tokio::test]
async fn upload_recovery_by_id_respects_existing_lease_and_fences_generation() {
    let (state, recording) = build_env().await;
    chv_webui_bff::handlers::images::ensure_image_recovery_schema(&state.pool)
        .await
        .unwrap();
    let now = chv_common::now_unix_ms();
    let future = now + 600_000;
    sqlx::query(
        "INSERT INTO image_upload_recovery \
         (operation_id, image_id, node_id, idempotency_store_key, requested_by, \
          expected_size_bytes, phase, last_error, lease_unix_ms, lease_owner, \
          lease_generation, created_unix_ms, updated_unix_ms) \
         VALUES ('op-live-lease', 'img-live-lease', 'n-1', NULL, 'u-op', 32, \
                 'uploading', NULL, ?, 'owner-live', 7, ?, ?)",
    )
    .bind(future)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .unwrap();

    chv_webui_bff::handlers::images::recover_upload_operation_by_id(
        &state.pool,
        &state.mutations,
        "op-live-lease",
    )
    .await
    .unwrap();
    assert!(recording.deletes().is_empty());
    assert!(recording.releases().is_empty());
    let (phase, owner, generation, lease): (String, Option<String>, i64, i64) = sqlx::query_as(
        "SELECT phase, lease_owner, lease_generation, lease_unix_ms \
         FROM image_upload_recovery WHERE operation_id = 'op-live-lease'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (phase.as_str(), owner.as_deref(), generation, lease),
        ("uploading", Some("owner-live"), 7, future),
        "by-id recovery must not steal a live lease"
    );

    sqlx::query(
        "UPDATE image_upload_recovery SET lease_unix_ms = 0 WHERE operation_id = 'op-live-lease'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    chv_webui_bff::handlers::images::recover_upload_operation_by_id(
        &state.pool,
        &state.mutations,
        "op-live-lease",
    )
    .await
    .unwrap();
    assert_eq!(recording.deletes().len(), 1);
    assert_eq!(recording.releases(), vec!["op-live-lease".to_string()]);
    let (phase, owner, generation): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT phase, lease_owner, lease_generation \
         FROM image_upload_recovery WHERE operation_id = 'op-live-lease'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        (phase.as_str(), owner.as_deref(), generation),
        ("released", None, 8),
        "expired lease acquisition must advance the fencing generation"
    );
}

#[tokio::test]
async fn image_recovery_prunes_bounded_terminal_rows_and_preserves_active_or_attention() {
    let (state, _recording) = build_env().await;
    chv_webui_bff::handlers::images::ensure_image_recovery_schema(&state.pool)
        .await
        .unwrap();
    let now = chv_common::now_unix_ms();
    let old = now - (8 * 24 * 60 * 60 * 1000);
    let future = now + 600_000;

    for index in 0..130 {
        sqlx::query(
            "INSERT INTO image_delete_recovery \
             (operation_id, idempotency_store_key, image_id, node_id, source_url, display_name, \
              requested_by, previous_status, phase, artifact_deleted, artifact_existed, \
              artifact_replayed, artifact_path, last_error, lease_unix_ms, lease_owner, \
              lease_generation, created_unix_ms, updated_unix_ms) \
             VALUES (?, NULL, ?, 'n-1', NULL, 'old-completed', 'u-op', 'available', \
                     'completed', 1, 1, 0, '/old', NULL, 0, NULL, 0, ?, ?)",
        )
        .bind(format!("op-old-completed-{index}"))
        .bind(format!("img-old-completed-{index}"))
        .bind(old)
        .bind(old)
        .execute(&state.pool)
        .await
        .unwrap();
    }
    for (operation_id, image_id, phase, updated, lease) in [
        (
            "op-recent-completed",
            "img-recent-completed",
            "completed",
            now,
            0,
        ),
        (
            "op-old-attention",
            "img-old-attention",
            "needs_attention",
            old,
            0,
        ),
        ("op-old-claimed", "img-old-claimed", "claimed", old, future),
    ] {
        sqlx::query(
            "INSERT INTO image_delete_recovery \
             (operation_id, idempotency_store_key, image_id, node_id, source_url, display_name, \
              requested_by, previous_status, phase, lease_unix_ms, lease_owner, \
              lease_generation, created_unix_ms, updated_unix_ms) \
             VALUES (?, NULL, ?, 'n-1', NULL, 'keep-delete', 'u-op', 'available', \
                     ?, ?, 'owner-live', 3, ?, ?)",
        )
        .bind(operation_id)
        .bind(image_id)
        .bind(phase)
        .bind(lease)
        .bind(old)
        .bind(updated)
        .execute(&state.pool)
        .await
        .unwrap();
    }

    for (operation_id, image_id, phase, updated, lease) in [
        ("op-old-released", "img-old-released", "released", old, 0),
        (
            "op-recent-released",
            "img-recent-released",
            "released",
            now,
            0,
        ),
        (
            "op-old-uploading",
            "img-old-uploading",
            "uploading",
            old,
            future,
        ),
        (
            "op-old-committed",
            "img-old-committed",
            "committed",
            old,
            future,
        ),
    ] {
        sqlx::query(
            "INSERT INTO image_upload_recovery \
             (operation_id, image_id, node_id, idempotency_store_key, requested_by, \
              expected_size_bytes, phase, last_error, lease_unix_ms, lease_owner, \
              lease_generation, created_unix_ms, updated_unix_ms) \
             VALUES (?, ?, 'n-1', NULL, 'u-op', 32, ?, NULL, ?, 'owner-live', 2, ?, ?)",
        )
        .bind(operation_id)
        .bind(image_id)
        .bind(phase)
        .bind(lease)
        .bind(old)
        .bind(updated)
        .execute(&state.pool)
        .await
        .unwrap();
    }

    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await,
        0,
        "future-leased active delete must not be processed"
    );
    let remaining_old_completed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM image_delete_recovery \
         WHERE operation_id LIKE 'op-old-completed-%'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        remaining_old_completed, 2,
        "pruning must be bounded to the per-sweep batch limit (128 of 130)"
    );
    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_deletes(&state).await,
        0
    );
    let remaining_old_completed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM image_delete_recovery \
         WHERE operation_id LIKE 'op-old-completed-%'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(remaining_old_completed, 0);
    for operation_id in ["op-recent-completed", "op-old-attention", "op-old-claimed"] {
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM image_delete_recovery WHERE operation_id = ?")
                .bind(operation_id)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(exists, 1, "delete row {operation_id} must be preserved");
    }

    assert_eq!(
        chv_webui_bff::handlers::images::recover_stale_image_uploads(&state).await,
        0,
        "future-leased active upload rows must not be processed"
    );
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT operation_id FROM image_upload_recovery ORDER BY operation_id")
            .fetch_all(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        remaining,
        vec![
            "op-old-committed".to_string(),
            "op-old-uploading".to_string(),
            "op-recent-released".to_string(),
        ],
        "old released upload rows are pruned; active and recent terminal rows remain"
    );
}
