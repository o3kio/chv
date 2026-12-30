// P7-6 re-home service real-store tests.

use chv_controlplane_store::test_util::TestDb;
use chv_controlplane_store::{
    AddNodeRehomePlanEntryInput, CancelNodeRehomePlanInput, CreateNodeRehomePlanInput,
    DesiredStateRepository, EventRepository, LeasePurpose, MigrationEndpointInput,
    MigrationEndpointRepository, MigrationRepository, NfsMountInput, NfsMountRepository,
    NfsMountStatus, NodeRehomePlanEntryRow, NodeRehomePlanRow, NodeRehomePlanState,
    NodeRehomeRepository, NodeRepository, OperationRepository,
    ResolveNodeRehomeEntryAttentionInput, ResolveNodeRehomePlanInput, SendInvocation,
    StartNodeRehomeEntryPreflightInput, StorePool, VolumeLeaseRepository, AUDIT_OUTCOME_SUCCESS,
    DESIRED_GENERATION_AUTO,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};
use control_plane_node_api::control_plane_node_api as proto;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::lifecycle::{LifecycleService, LifecycleServiceImplementation};
use crate::migration_tls::test_support::{seed_node_migration_tls, test_policy};
use crate::NodeRehomeService;

const GIB: i64 = 1024 * 1024 * 1024;

fn rfc(ms: i64) -> String {
    let seconds = ms.div_euclid(1_000);
    let instant = time::OffsetDateTime::from_unix_timestamp(seconds).expect("valid epoch seconds");
    chv_common::datetime::format_rfc3339_seconds(instant)
}

fn cidr() -> chv_config::Ipv4Cidr {
    "10.44.0.0/24".parse().expect("valid migration cidr")
}

async fn seed_node(
    pool: &StorePool,
    node_id: &str,
    migration_address: &str,
    management_address: &str,
    now_ms: i64,
) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "INSERT INTO nodes \
         (node_id, hostname, display_name, agent_advertise_addr, agent_grpc_address, \
          membership_state) \
         VALUES (?, ?, ?, ?, ?, 'active')",
    )
    .bind(node_id)
    .bind(format!("host-{node_id}"))
    .bind(format!("Node {node_id}"))
    .bind(management_address)
    .bind(management_address)
    .execute(pool)
    .await
    .expect("insert node");

    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, scheduling_paused) \
         VALUES (?, 1, 'TenantReady', 0)",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .expect("insert node desired state");

    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, last_seen_at, observed_at) \
         VALUES (?, 1, 'TenantReady', 'healthy', ?, ?)",
    )
    .bind(node_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert node observed state");

    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, storage_classes, \
          network_capabilities, labels, authority_mode, last_reported_at) \
         VALUES (?, 'x86_64', 8, ?, '[\"nfs\"]', \
                 '[\"bridge\",\"vlan-access\",\"vlan-uplink:eno1:mtu=1500\"]', \
                 '{\"cpu_baseline\":\"x86-64-v2\"}', 'core-managed', ?)",
    )
    .bind(node_id)
    .bind(8 * GIB)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert node inventory");

    NfsMountRepository::new(pool.clone())
        .upsert(&NfsMountInput {
            node_id: NodeId::new(node_id).expect("valid node id"),
            mount_path: "/mnt/chv-shared".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.2".into(),
            options: Some("rw,vers=4.2,hard,proto=tcp".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(9_001),
            gid: Some(9_002),
            capacity_bytes: 1024 * GIB,
            available_bytes: 768 * GIB,
            validated_unix_ms: now_ms,
            status: NfsMountStatus::Ok,
            detail: None,
        })
        .await
        .expect("seed nfs facts");

    MigrationEndpointRepository::new(pool.clone())
        .upsert(&MigrationEndpointInput {
            node_id: NodeId::new(node_id).expect("valid node id"),
            advertise_address: migration_address.parse().expect("valid migration IPv4"),
            validated_unix_ms: now_ms,
        })
        .await
        .expect("seed migration endpoint");
    seed_node_migration_tls(pool, node_id, migration_address, now_ms).await;
}

async fn seed_vm(pool: &StorePool, vm_id: &str, source_node_id: &str, now_ms: i64) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "INSERT INTO vms \
         (vm_id, node_id, display_name, hv_memory_shared, placement_generation) \
         VALUES (?, ?, ?, 1, 1)",
    )
    .bind(vm_id)
    .bind(source_node_id)
    .bind(vm_id)
    .execute(pool)
    .await
    .expect("insert vm");

    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, target_node_id, cpu_count, memory_bytes, \
          desired_power_state) \
         VALUES (?, 1, ?, 1, ?, 'Running')",
    )
    .bind(vm_id)
    .bind(source_node_id)
    .bind(GIB)
    .execute(pool)
    .await
    .expect("insert vm desired state");

    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, observed_at) \
         VALUES (?, 1, 'Running', ?, ?)",
    )
    .bind(vm_id)
    .bind(source_node_id)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert vm observed state");
}

async fn seed_volume(
    pool: &StorePool,
    volume_id: &str,
    vm_id: &str,
    storage_class: &str,
    image_type: &str,
    migratable: bool,
) {
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(volume_id)
    .bind(volume_id)
    .bind(GIB)
    .bind(storage_class)
    .bind(image_type)
    .bind(i64::from(migratable))
    .execute(pool)
    .await
    .expect("insert volume");

    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, attached_vm_id, read_only) \
         VALUES (?, 1, ?, 0)",
    )
    .bind(volume_id)
    .bind(vm_id)
    .execute(pool)
    .await
    .expect("attach volume");
}

async fn seed_lease(pool: &StorePool, volume_id: &str, node_id: &str, now_ms: i64) {
    VolumeLeaseRepository::new(pool.clone())
        .acquire(
            &ResourceId::new(volume_id).expect("valid volume id"),
            &NodeId::new(node_id).expect("valid node id"),
            "op-rehome-lease",
            LeasePurpose::Write,
            now_ms,
        )
        .await
        .expect("acquire source volume lease");
}

struct FakeCorePreflightState {
    node_id: String,
    status: i32,
    version: u64,
    power: String,
    observed_at_ms: i64,
    observe_calls: AtomicUsize,
    cancel_calls: AtomicUsize,
}

struct FakeCorePreflightAgent {
    state: Arc<FakeCorePreflightState>,
}

macro_rules! fake_core_preflight_agent_impl {
    ($($stub:ident($request:ty)),* $(,)?) => {
        #[tonic::async_trait]
        impl proto::lifecycle_service_server::LifecycleService for FakeCorePreflightAgent {
            async fn observe_vm_core_state(
                &self,
                request: tonic::Request<proto::ObserveVmCoreStateRequest>,
            ) -> Result<tonic::Response<proto::ObserveVmCoreStateResponse>, tonic::Status>
            {
                self.state.observe_calls.fetch_add(1, Ordering::SeqCst);
                let inner = request.into_inner();
                let operation_id = inner
                    .meta
                    .as_ref()
                    .map(|meta| meta.operation_id.clone())
                    .unwrap_or_default();
                Ok(tonic::Response::new(proto::ObserveVmCoreStateResponse {
                    meta: Some(proto::ResultMeta {
                        operation_id,
                        status: chv_common::ACK_STATUS_OK.to_string(),
                        node_observed_generation: self.state.version.to_string(),
                        error_code: String::new(),
                        human_summary: "observed".to_string(),
                        receiver_url: String::new(),
                    }),
                    node_id: self.state.node_id.clone(),
                    vm_id: inner.vm_id,
                    status: self.state.status,
                    resource_version: self.state.version,
                    requested_power_state: self.state.power.clone(),
                    observed_power_state: self.state.power.clone(),
                    observed_at_ms: self.state.observed_at_ms,
                    ..Default::default()
                }))
            }

            async fn snapshot_volume(
                &self,
                _request: tonic::Request<proto::SnapshotVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn restore_volume(
                &self,
                _request: tonic::Request<proto::RestoreVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn clone_volume(
                &self,
                _request: tonic::Request<proto::CloneVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn ping_vmm(
                &self,
                _request: tonic::Request<proto::PingVmmRequest>,
            ) -> Result<tonic::Response<proto::PingVmmResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn get_operation_status(
                &self,
                _request: tonic::Request<proto::GetOperationStatusRequest>,
            ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn probe_volume_artifact(
                &self,
                _request: tonic::Request<proto::ProbeVolumeArtifactRequest>,
            ) -> Result<tonic::Response<proto::ProbeVolumeArtifactResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn stat_volume_snapshot(
                &self,
                _request: tonic::Request<proto::StatVolumeSnapshotRequest>,
            ) -> Result<tonic::Response<proto::StatVolumeSnapshotResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn get_volume_migration_status(
                &self,
                _request: tonic::Request<proto::GetVolumeMigrationStatusRequest>,
            ) -> Result<tonic::Response<proto::VolumeMigrationStatusResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn commit_volume_migration(
                &self,
                _request: tonic::Request<proto::CommitVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::CommitVolumeMigrationResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn cancel_volume_migration(
                &self,
                _request: tonic::Request<proto::CancelVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn close_volume_migration(
                &self,
                _request: tonic::Request<proto::CloseVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            async fn destroy_volume_migration(
                &self,
                _request: tonic::Request<proto::DestroyVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
            $(
                async fn $stub(
                    &self,
                    _request: tonic::Request<$request>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }
            )*
        }
    };
}

fake_core_preflight_agent_impl!(
    create_vm(proto::CreateVmRequest),
    create_volume(proto::CreateVolumeRequest),
    delete_volume(proto::DeleteVolumeRequest),
    apply_network_policy(proto::ApplyNetworkPolicyRequest),
    start_vm(proto::StartVmRequest),
    stop_vm(proto::StopVmRequest),
    reboot_vm(proto::RebootVmRequest),
    delete_vm(proto::DeleteVmRequest),
    resize_vm(proto::ResizeVmRequest),
    pause_vm(proto::PauseVmRequest),
    resume_vm(proto::ResumeVmRequest),
    power_button_vm(proto::PowerButtonVmRequest),
    attach_volume(proto::AttachVolumeRequest),
    detach_volume(proto::DetachVolumeRequest),
    resize_volume(proto::ResizeVolumeRequest),
    delete_volume_snapshot(proto::DeleteVolumeSnapshotRequest),
    add_disk(proto::AddDiskRequest),
    remove_device(proto::RemoveDeviceRequest),
    add_net(proto::AddNetRequest),
    attach_network(proto::AttachNetworkRequest),
    detach_network(proto::DetachNetworkRequest),
    replace_network_attachment(proto::ReplaceNetworkAttachmentRequest),
    attach_iso_media(proto::AttachIsoMediaRequest),
    detach_iso_media(proto::DetachIsoMediaRequest),
    update_boot_order(proto::UpdateBootOrderRequest),
    resize_disk(proto::ResizeDiskRequest),
    snapshot_vm(proto::SnapshotVmRequest),
    restore_snapshot(proto::RestoreSnapshotRequest),
    coredump_vm(proto::CoredumpVmRequest),
    pause_node_scheduling(proto::PauseNodeSchedulingRequest),
    resume_node_scheduling(proto::ResumeNodeSchedulingRequest),
    drain_node(proto::DrainNodeRequest),
    enter_maintenance(proto::EnterMaintenanceRequest),
    exit_maintenance(proto::ExitMaintenanceRequest),
    remove_node(proto::RemoveNodeRequest),
    start_network(proto::StartNetworkRequest),
    stop_network(proto::StopNetworkRequest),
    restart_network(proto::RestartNetworkRequest),
    migrate_vm(proto::MigrateVmRequest),
    update_overlay(proto::UpdateOverlayRequest),
    send_gratuitous_arp(proto::SendGratuitousArpRequest),
    resolve_inspect_required_operation(proto::ResolveInspectRequiredOperationRequest),
    migrate_volume(proto::MigrateVolumeRequest),
    inject_nmi_vm(proto::InjectNmiVmRequest),
);

#[tonic::async_trait]
impl proto::migration_control_service_server::MigrationControlService for FakeCorePreflightAgent {
    async fn cancel_migration(
        &self,
        _request: tonic::Request<proto::CancelMigrationRequest>,
    ) -> Result<tonic::Response<proto::CancelMigrationResponse>, tonic::Status> {
        self.state.cancel_calls.fetch_add(1, Ordering::SeqCst);
        Ok(tonic::Response::new(proto::CancelMigrationResponse {
            cancelled: true,
            outcome: "cancelled".to_string(),
        }))
    }
}

fn spawn_fake_agent(
    socket: &std::path::Path,
    state: Arc<FakeCorePreflightState>,
) -> tokio::task::JoinHandle<()> {
    let listener = tokio::net::UnixListener::bind(socket).expect("bind fake agent");
    let incoming = tokio_stream::wrappers::UnixListenerStream::new(listener);
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(
                proto::lifecycle_service_server::LifecycleServiceServer::new(
                    FakeCorePreflightAgent {
                        state: state.clone(),
                    },
                ),
            )
            .add_service(
                proto::migration_control_service_server::MigrationControlServiceServer::new(
                    FakeCorePreflightAgent { state },
                ),
            )
            .serve_with_incoming(incoming)
            .await;
    })
}

struct RehomeFixture {
    pool: StorePool,
    dir: tempfile::TempDir,
    source_state: Arc<FakeCorePreflightState>,
    dest_state: Arc<FakeCorePreflightState>,
    source_server: tokio::task::JoinHandle<()>,
    dest_server: tokio::task::JoinHandle<()>,
    now_ms: i64,
}

impl RehomeFixture {
    async fn new() -> Self {
        Self::with_setup(SetupVm::MigratableWithLease).await
    }

    async fn without_lease() -> Self {
        Self::with_setup(SetupVm::MigratableWithoutLease).await
    }

    async fn with_setup(setup_vm: SetupVm) -> Self {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let now_ms = chv_common::now_unix_ms();
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11", now_ms).await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12", now_ms).await;
        match setup_vm {
            SetupVm::MigratableWithLease => {
                seed_vm(&pool, "vm-a", "node-a", now_ms).await;
                seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;
                seed_lease(&pool, "vol-a", "node-a", now_ms).await;
            }
            SetupVm::MigratableWithoutLease => {
                seed_vm(&pool, "vm-a", "node-a", now_ms).await;
                seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;
            }
        }
        let source_state = Arc::new(FakeCorePreflightState {
            node_id: "node-a".to_string(),
            status: proto::ObserveVmCoreStateStatus::Found as i32,
            version: 11,
            power: "running".to_string(),
            observed_at_ms: now_ms,
            observe_calls: AtomicUsize::new(0),
            cancel_calls: AtomicUsize::new(0),
        });
        let dest_state = Arc::new(FakeCorePreflightState {
            node_id: "node-b".to_string(),
            status: proto::ObserveVmCoreStateStatus::Absent as i32,
            version: 0,
            power: String::new(),
            observed_at_ms: now_ms,
            observe_calls: AtomicUsize::new(0),
            cancel_calls: AtomicUsize::new(0),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let source_server = spawn_fake_agent(&dir.path().join("node-a.sock"), source_state.clone());
        let dest_server = spawn_fake_agent(&dir.path().join("node-b.sock"), dest_state.clone());
        Self {
            pool,
            dir,
            source_state,
            dest_state,
            source_server,
            dest_server,
            now_ms,
        }
    }

    async fn add_migratable_vm(&self, vm_id: &str) {
        let volume_id = format!("vol-{vm_id}");
        seed_vm(&self.pool, vm_id, "node-a", self.now_ms).await;
        seed_volume(&self.pool, &volume_id, vm_id, "nfs", "raw", true).await;
        seed_lease(&self.pool, &volume_id, "node-a", self.now_ms).await;
    }

    async fn add_local_storage_vm(&self, vm_id: &str) {
        let volume_id = format!("vol-{vm_id}");
        seed_vm(&self.pool, vm_id, "node-a", self.now_ms).await;
        seed_volume(&self.pool, &volume_id, vm_id, "local", "raw", false).await;
    }

    fn egress_pattern(&self) -> String {
        self.dir
            .path()
            .join("{node_id}.sock")
            .to_string_lossy()
            .into_owned()
    }

    fn service(&self) -> LifecycleServiceImplementation {
        self.service_with_cidr(Some(cidr()))
    }

    fn service_with_cidr(
        &self,
        migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    ) -> LifecycleServiceImplementation {
        LifecycleServiceImplementation::new(
            NodeRepository::new(self.pool.clone()),
            OperationRepository::new(self.pool.clone()),
            EventRepository::new(self.pool.clone()),
            DesiredStateRepository::new(self.pool.clone()),
        )
        .with_migration_network_cidr(migration_network_cidr)
        .with_migration_tls_policy(test_policy())
        .with_node_egress(crate::NodeClientPool::new(), self.egress_pattern())
    }

    fn service_without_migration_cidr(&self) -> LifecycleServiceImplementation {
        self.service_with_cidr(None)
    }

    fn stop(&self) {
        self.source_server.abort();
        self.dest_server.abort();
    }
}

enum SetupVm {
    MigratableWithLease,
    MigratableWithoutLease,
}

fn drain_request(
    node_id: &str,
    operation_id: &str,
    allow_workload_stop: bool,
) -> proto::DrainNodeRequest {
    proto::DrainNodeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.to_string(),
            requested_by: "operator".to_string(),
            target_node_id: node_id.to_string(),
            desired_state_version: chv_controlplane_store::DESIRED_GENERATION_AUTO.to_string(),
            request_unix_ms: chv_common::now_unix_ms(),
        }),
        node_id: node_id.to_string(),
        allow_workload_stop,
    }
}

fn maintenance_request(
    node_id: &str,
    operation_id: &str,
    force: bool,
    reason: &str,
) -> proto::EnterMaintenanceRequest {
    proto::EnterMaintenanceRequest {
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.to_string(),
            requested_by: "operator".to_string(),
            target_node_id: node_id.to_string(),
            desired_state_version: chv_controlplane_store::DESIRED_GENERATION_AUTO.to_string(),
            request_unix_ms: chv_common::now_unix_ms(),
        }),
        node_id: node_id.to_string(),
        reason: reason.to_string(),
        force,
    }
}

async fn plans_for_node(
    pool: &StorePool,
    node_id: &str,
) -> Vec<chv_controlplane_store::NodeRehomePlanRow> {
    NodeRehomeRepository::new(pool.clone())
        .list_plans_for_node(node_id)
        .await
        .expect("list plans")
}

async fn operation_status(pool: &StorePool, operation_id: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
        .bind(operation_id)
        .fetch_one(pool)
        .await
        .expect("read operation status")
}

fn drain_request_with_target(
    node_id: &str,
    operation_id: &str,
    target_node_id: &str,
    allow_workload_stop: bool,
) -> proto::DrainNodeRequest {
    let mut request = drain_request(node_id, operation_id, allow_workload_stop);
    if let Some(meta) = request.meta.as_mut() {
        meta.target_node_id = target_node_id.to_string();
    }
    request
}

async fn entry_for(pool: &StorePool, plan_id: &str, vm_id: &str) -> NodeRehomePlanEntryRow {
    NodeRehomeRepository::new(pool.clone())
        .get_entry(plan_id, vm_id)
        .await
        .expect("read entry")
        .expect("entry exists")
}

async fn plan_by_id(pool: &StorePool, plan_id: &str) -> NodeRehomePlanRow {
    NodeRehomeRepository::new(pool.clone())
        .get_plan(plan_id)
        .await
        .expect("read plan")
        .expect("plan exists")
}

async fn count_rows(pool: &StorePool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

async fn vm_is_still_running(pool: &StorePool, vm_id: &str) {
    let (runtime_status, node_id, desired_power): (String, Option<String>, String) =
        sqlx::query_as(
            "SELECT vos.runtime_status, vos.node_id, vds.desired_power_state \
           FROM vm_observed_state vos \
           JOIN vm_desired_state vds ON vds.vm_id = vos.vm_id \
          WHERE vos.vm_id = ?",
        )
        .bind(vm_id)
        .fetch_one(pool)
        .await
        .expect("read VM running state");
    assert_eq!(runtime_status, "Running", "{vm_id} must remain running");
    assert_eq!(
        node_id.as_deref(),
        Some("node-a"),
        "{vm_id} stayed on source"
    );
    assert_eq!(desired_power, "Running", "{vm_id} desired power unchanged");
}

const REHOME_AUDIT_ALLOWED_KEYS: &[&str] = &[
    "allow_workload_stop",
    "desired_state",
    "destination_node_id",
    "entry_state",
    "force",
    "generation",
    "may_run_workloads",
    "migration_id",
    "migration_phase",
    "node_id",
    "observed_at_ms",
    "operation_id",
    "placement_generation",
    "plan_id",
    "reason",
    "refusal_code",
    "result",
    "state",
    "target_node_id",
    "vm_id",
];

#[derive(Debug)]
struct CollectedAuditRow {
    outbox_id: String,
    audit_id: String,
    action: String,
    resource_id: Option<String>,
    operation_id: Option<String>,
    outcome: String,
    metadata: serde_json::Value,
}

async fn collect_audit_rows(pool: &StorePool) -> Vec<CollectedAuditRow> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT outbox_id, audit_id, payload FROM audit_outbox ORDER BY created_at_ms, audit_id",
    )
    .fetch_all(pool)
    .await
    .expect("read audit outbox");
    rows.into_iter()
        .map(|(outbox_id, audit_id, payload)| {
            let payload: serde_json::Value =
                serde_json::from_str(&payload).expect("outbox payload JSON");
            let metadata_raw = payload["metadata"]
                .as_str()
                .expect("audit metadata is a JSON string");
            let metadata: serde_json::Value =
                serde_json::from_str(metadata_raw).expect("audit metadata JSON");
            CollectedAuditRow {
                outbox_id,
                audit_id,
                action: payload["action"]
                    .as_str()
                    .expect("audit action")
                    .to_string(),
                resource_id: payload["resource_id"].as_str().map(str::to_string),
                operation_id: payload["operation_id"].as_str().map(str::to_string),
                outcome: payload["outcome"]
                    .as_str()
                    .expect("audit outcome")
                    .to_string(),
                metadata,
            }
        })
        .collect()
}

fn assert_rehome_audit_rows_allowlisted_and_unique(rows: &[CollectedAuditRow]) {
    let mut outbox_ids = std::collections::HashSet::new();
    let mut audit_ids = std::collections::HashSet::new();
    for row in rows {
        assert!(
            outbox_ids.insert(row.outbox_id.clone()),
            "duplicate outbox id {}",
            row.outbox_id
        );
        assert!(
            audit_ids.insert(row.audit_id.clone()),
            "duplicate audit id {}",
            row.audit_id
        );
        let object = row
            .metadata
            .as_object()
            .unwrap_or_else(|| panic!("metadata must be a JSON object: {:?}", row));
        for (key, value) in object {
            assert!(
                REHOME_AUDIT_ALLOWED_KEYS.contains(&key.as_str()),
                "non-allowlisted audit metadata key {key:?} in {}",
                row.action
            );
            assert!(
                value.is_string() || value.is_number() || value.is_boolean() || value.is_null(),
                "audit metadata value for {key:?} must be scalar"
            );
        }
    }
}

fn action_index<'a>(rows: &'a [CollectedAuditRow], action: &'a str) -> Vec<&'a CollectedAuditRow> {
    rows.iter().filter(|row| row.action == action).collect()
}

fn rendered_metric_with_labels(text: &str, metric: &str, labels: &[(&str, &str)]) -> bool {
    text.lines().any(|line| {
        let head = line.rsplit_once(' ').map(|(head, _)| head).unwrap_or(line);
        let name_matches = head == metric
            || head.starts_with(&format!("{metric}{{"))
            || head.starts_with(&format!("{metric}_"));
        name_matches
            && labels
                .iter()
                .all(|(key, value)| head.contains(&format!("{key}=\"{value}\"")))
    })
}

fn rendered_metric_sample(text: &str, metric: &str, labels: &[(&str, &str)]) -> Option<f64> {
    text.lines().find_map(|line| {
        let (head, value) = line.rsplit_once(' ')?;
        if head != metric && !head.starts_with(&format!("{metric}{{")) {
            return None;
        }
        if !labels
            .iter()
            .all(|(key, value)| head.contains(&format!("{key}=\"{value}\"")))
        {
            return None;
        }
        value.parse::<f64>().ok()
    })
}

fn local_metrics_runtime<T, Fut>(
    future: impl FnOnce(metrics_exporter_prometheus::PrometheusHandle) -> Fut,
) -> (T, String)
where
    Fut: std::future::Future<Output = T>,
{
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime");
    let output =
        metrics::with_local_recorder(&recorder, || runtime.block_on(future(handle.clone())));
    (output, handle.render())
}

#[tokio::test]
async fn node_rehome_service_api_is_frozen_present() {
    fn assert_api(_: fn(LifecycleServiceImplementation) -> crate::NodeRehomeService) {}
    let _report = crate::NodeRehomeTickReport::default();
    assert_api(crate::NodeRehomeService::new);
}

#[tokio::test]
async fn no_workload_drain_completes_only_with_fresh_node_empty_proof_and_stays_draining() {
    let db = TestDb::new().await;
    let pool = db.pool.clone();
    let now_ms = chv_common::now_unix_ms();
    seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11", now_ms).await;
    // Preserve node tuning across drain.
    sqlx::query("UPDATE node_desired_state SET scheduling_paused = 1 WHERE node_id = 'node-a'")
        .execute(&pool)
        .await
        .unwrap();
    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
    .with_migration_network_cidr(Some(cidr()))
    .with_migration_tls_policy(test_policy());

    let ack = service
        .drain_node(drain_request("node-a", "op-drain-empty", false), None)
        .await
        .expect("no-workload drain accepted");
    let operation_id = ack.result.unwrap().operation_id;
    assert_eq!(
        operation_status(&pool, &operation_id).await,
        ("Succeeded".to_string(), None)
    );

    let plans = plans_for_node(&pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan = &plans[0];
    assert_eq!(plan.state, "Completed");
    assert_eq!(plan.node_id, "node-a");
    let proof_observed = plan
        .node_empty_proof_observed_at_ms
        .expect("fresh proof timestamp");
    let now_after = chv_common::now_unix_ms();
    assert!(proof_observed <= now_after);
    assert!(now_after - proof_observed <= 60_000);
    let evidence: serde_json::Value = serde_json::from_str(
        plan.node_empty_proof_evidence_json
            .as_deref()
            .expect("proof evidence"),
    )
    .expect("proof JSON");
    assert_eq!(evidence["node_id"], "node-a");
    assert_eq!(evidence["may_run_workloads"], 0);

    let (desired, paused): (String, i64) = sqlx::query_as(
        "SELECT desired_state, scheduling_paused FROM node_desired_state WHERE node_id = 'node-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        desired, "Draining",
        "completed plan never auto-enters Maintenance"
    );
    assert_eq!(paused, 1, "drain must preserve node tuning");
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = 'node-a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(membership, "active");

    // A terminal plan does not poison the node: a later explicit drain request
    // with a new operation identity creates a fresh plan.
    let second_ack = service
        .drain_node(drain_request("node-a", "op-drain-empty-2", false), None)
        .await
        .expect("later explicit drain after terminal plan accepted");
    let second_operation = second_ack.result.unwrap().operation_id;
    assert_eq!(
        operation_status(&pool, &second_operation).await,
        ("Succeeded".to_string(), None)
    );
    let plans = plans_for_node(&pool, "node-a").await;
    assert_eq!(plans.len(), 2);
    assert!(plans.iter().all(|plan| plan.state == "Completed"));
    assert_ne!(plans[0].plan_id, plans[1].plan_id);
}

#[tokio::test]
async fn migratable_plan_drives_strict_preflight_to_bound_core_migration() {
    let fixture = RehomeFixture::new().await;
    let service = fixture.service();
    let ack = service
        .drain_node(drain_request("node-a", "op-drain-migratable", false), None)
        .await
        .expect("drain accepted");
    let drain_operation_id = ack.result.unwrap().operation_id;

    let plans = plans_for_node(&fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan_id = plans[0].plan_id.clone();
    assert_eq!(plans[0].state, "Active");
    let repo = NodeRehomeRepository::new(fixture.pool.clone());
    let entry = repo
        .get_entry(&plan_id, "vm-a")
        .await
        .unwrap()
        .expect("entry");
    assert_eq!(
        entry.state, "Pending",
        "drain only preflights; drive_plans migrates"
    );

    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM migrations")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(migrations, 0);

    let rehome = NodeRehomeService::new(fixture.service());
    let now_ms = chv_common::now_unix_ms();
    let report = rehome.drive_plans(now_ms).await.expect("drive tick");
    assert!(report.driven_entries >= 1, "{report:?}");

    let entry = repo
        .get_entry(&plan_id, "vm-a")
        .await
        .unwrap()
        .expect("entry");
    assert_eq!(entry.state, "Migrating", "{entry:?}");
    let destination = entry.destination_node_id.as_deref();
    assert_eq!(destination, Some("node-b"));
    let migration_id = entry.migration_id.as_deref().expect("migration id");
    let operation_id = entry.operation_id.as_deref().expect("operation id");
    assert!(operation_id.starts_with("RehomeMigrate-"), "{operation_id}");
    assert_eq!(migration_id, format!("mig-{operation_id}"));

    let migration = MigrationRepository::new(fixture.pool.clone())
        .get(migration_id)
        .await
        .unwrap()
        .expect("migration row");
    assert_eq!(migration.migration_lane, "core");
    assert_eq!(migration.mode, "shared_storage_memory");
    assert_eq!(migration.phase, "PreflightPassed");
    assert_eq!(migration.vm_id, "vm-a");
    assert_eq!(migration.source_node_id, "node-a");
    assert_eq!(migration.destination_node_id, "node-b");
    assert_eq!(migration.operation_id, operation_id);
    assert_eq!(
        entry.source_expected_vm_version,
        migration.source_expected_vm_version
    );
    assert_eq!(
        entry.destination_expected_vm_version,
        migration.destination_expected_vm_version
    );
    assert_eq!(
        entry.placement_generation,
        migration.core_placement_generation
    );
    assert_eq!(entry.handoff_epoch, migration.core_handoff_epoch);
    assert!(entry.source_expected_vm_version.unwrap_or(0) > 0);
    assert!(entry.destination_expected_vm_version.unwrap_or(0) > 0);
    assert!(entry.handoff_epoch.unwrap_or(0) > 0);
    assert!(entry.preflight_report_json.is_some());

    let (op_status, corr): (String, Option<String>) =
        sqlx::query_as("SELECT status, correlation_id FROM operations WHERE operation_id = ?")
            .bind(operation_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(op_status, "Accepted");
    assert_eq!(
        corr.as_deref(),
        Some("source=node-a:dest=node-b:mode=shared_storage_memory")
    );
    assert_eq!(
        operation_status(&fixture.pool, &drain_operation_id).await,
        ("Succeeded".to_string(), None)
    );
    assert_eq!(fixture.source_state.observe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.dest_state.observe_calls.load(Ordering::SeqCst), 1);
    let desired: String =
        sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = 'node-a'")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(desired, "Draining");
    fixture.stop();
}

async fn operation_rows_for(
    pool: &StorePool,
    operation_type: &str,
) -> Vec<(String, String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT operation_id, status, resource_id, error_code FROM operations \
         WHERE operation_type = ? ORDER BY created_at, operation_id",
    )
    .bind(operation_type)
    .fetch_all(pool)
    .await
    .expect("read operations")
}

async fn vm_power_states(pool: &StorePool, vm_id: &str) -> (String, String) {
    let (runtime, desired): (String, String) = sqlx::query_as(
        "SELECT vos.runtime_status, vds.desired_power_state \
           FROM vm_observed_state vos \
           JOIN vm_desired_state vds ON vds.vm_id = vos.vm_id \
          WHERE vos.vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(pool)
    .await
    .expect("read VM power states");
    (runtime, desired)
}

async fn set_migration_phase(
    pool: &StorePool,
    migration_id: &str,
    phase: &str,
    error_message: Option<&str>,
) {
    sqlx::query(
        "UPDATE migrations \
            SET phase = ?, error_message = ?, \
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
          WHERE migration_id = ?",
    )
    .bind(phase)
    .bind(error_message)
    .bind(migration_id)
    .execute(pool)
    .await
    .expect("update migration phase");
}

async fn mark_post_send_completed(pool: &StorePool, migration_id: &str) {
    let migrations = MigrationRepository::new(pool.clone());
    assert!(
        migrations
            .mark_core_destination_receiver_ready(migration_id)
            .await
            .expect("mark receiver ready"),
        "receiver-ready marker must be recorded"
    );
    assert_eq!(
        migrations
            .mark_core_send_invoked(migration_id)
            .await
            .expect("mark send invoked"),
        SendInvocation::Marked
    );
    assert!(
        migrations
            .mark_core_destination_activation_observed(migration_id)
            .await
            .expect("mark activation observed"),
        "activation marker must be recorded"
    );
    assert!(
        migrations
            .mark_core_destination_promoted(migration_id)
            .await
            .expect("mark destination promoted"),
        "promotion marker must be recorded"
    );
    set_migration_phase(pool, migration_id, "Completed", None).await;
}

async fn drive_bound_migration(
    fixture: &RehomeFixture,
    operation_id: &str,
) -> (String, String, String) {
    let ack = fixture
        .service()
        .drain_node(drain_request("node-a", operation_id, false), None)
        .await
        .expect("drain accepted");
    let _ = ack.result.expect("drain ack result");
    let plans = plans_for_node(&fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan_id = plans[0].plan_id.clone();
    let rehome = NodeRehomeService::new(fixture.service());
    let report = rehome
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("drive tick");
    assert!(report.driven_entries >= 1, "{report:?}");
    let entry = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    assert_eq!(entry.state, "Migrating", "{entry:?}");
    let migration_id = entry.migration_id.clone().expect("migration id");
    let entry_operation_id = entry.operation_id.clone().expect("operation id");
    (plan_id, migration_id, entry_operation_id)
}

async fn cancel_plan_explicit(
    pool: &StorePool,
    plan_id: &str,
    reason: &str,
    action: &str,
) -> NodeRehomePlanRow {
    let plan = plan_by_id(pool, plan_id).await;
    let audit = crate::node_rehome::rehome_audit(
        action,
        plan_id,
        plan.operation_id.as_deref(),
        Some(serde_json::json!({
            "node_id": plan.node_id,
            "plan_id": plan_id,
            "state": "Cancelled",
            "reason": reason,
            "generation": plan.generation,
        })),
        AUDIT_OUTCOME_SUCCESS,
    );
    NodeRehomeRepository::new(pool.clone())
        .cancel_plan(
            &CancelNodeRehomePlanInput {
                plan_id: plan_id.to_string(),
                expected_state: plan.state_enum().expect("plan state"),
                expected_generation: plan.generation,
                reason: reason.to_string(),
                actor: Some("operator".to_string()),
            },
            Some(&audit),
        )
        .await
        .expect("cancel plan")
}

#[tokio::test]
async fn per_vm_preflight_refusal_blocks_entry_leaves_vm_running_and_fails_drain() {
    let fixture = RehomeFixture::without_lease().await;
    let result = fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-refused", false), None)
        .await;
    match result {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    fixture.stop();

    let plans = plans_for_node(&fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan = &plans[0];
    assert_eq!(
        plan.state, "Active",
        "mixed plan stays Active for later entries"
    );
    let entry = entry_for(&fixture.pool, &plan.plan_id, "vm-a").await;
    assert_eq!(entry.state, "Blocked");
    assert_eq!(
        entry.refusal_code.as_deref(),
        Some("MIGRATION_LEASE_CONFLICT")
    );
    assert!(
        entry
            .refusal_reason
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty()),
        "blocked entry must carry truthful reason"
    );
    assert!(entry.migration_id.is_none());
    vm_is_still_running(&fixture.pool, "vm-a").await;

    let drain_operation_id = plan
        .operation_id
        .as_deref()
        .expect("linked drain operation");
    assert_eq!(
        operation_status(&fixture.pool, drain_operation_id).await,
        ("Failed".to_string(), Some("DRAIN_BLOCKED".to_string())),
        "a blocked drain operation must never be falsely Succeeded"
    );
    assert!(operation_rows_for(&fixture.pool, "StopVm").await.is_empty());
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );

    // Blocked entries are never scheduled by drive_plans and have no legacy
    // fallback migration.
    let rehome = NodeRehomeService::new(fixture.service());
    let report = rehome
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("drive tick");
    assert_eq!(report.driven_entries, 0, "{report:?}");
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert_eq!(
        entry_for(&fixture.pool, &plan.plan_id, "vm-a").await.state,
        "Blocked"
    );
}

#[tokio::test]
async fn allow_workload_stop_keeps_explicit_stop_only_for_non_migratable_vms() {
    let fixture = RehomeFixture::new().await;
    fixture.add_local_storage_vm("vm-local").await;
    let ack = fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-stop-path", true), None)
        .await
        .expect("drain with explicit stop allowed");
    let operation_id = ack.result.expect("ack result").operation_id;
    assert_eq!(
        operation_status(&fixture.pool, &operation_id).await,
        ("Succeeded".to_string(), None)
    );

    let plans = plans_for_node(&fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan_id = plans[0].plan_id.clone();
    let migratable = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    let local = entry_for(&fixture.pool, &plan_id, "vm-local").await;
    assert_eq!(
        migratable.state, "Pending",
        "migratable VM evacuates via plan"
    );
    assert_eq!(local.state, "Blocked");
    assert_eq!(
        local.refusal_code.as_deref(),
        Some("MIGRATION_UNSUPPORTED_LOCAL_STORAGE")
    );
    assert!(local
        .refusal_reason
        .as_deref()
        .is_some_and(|reason| !reason.trim().is_empty()));
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );

    let stop_ops = operation_rows_for(&fixture.pool, "StopVm").await;
    assert_eq!(
        stop_ops.len(),
        1,
        "only the refused local-storage VM gets StopVm"
    );
    assert_eq!(stop_ops[0].2.as_deref(), Some("vm-local"));
    assert_eq!(stop_ops[0].1, "Accepted");
    let (runtime, desired) = vm_power_states(&fixture.pool, "vm-local").await;
    assert_eq!(
        runtime, "Running",
        "StopVm is only journaled, not a fake completion"
    );
    assert_eq!(desired, "Stopped", "explicit StopVm intent retained");
    let (migrating_runtime, migrating_desired) = vm_power_states(&fixture.pool, "vm-a").await;
    assert_eq!(migrating_runtime, "Running");
    assert_eq!(
        migrating_desired, "Running",
        "migratable VM is never converted to stop"
    );

    // Idempotent already-draining retry reconciles the scoped StopVm without
    // duplicating it and never converts the migratable entry to a stop.
    fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-stop-path", true), None)
        .await
        .expect("idempotent already-draining retry");
    let stop_ops_after = operation_rows_for(&fixture.pool, "StopVm").await;
    assert_eq!(stop_ops_after.len(), 1);
    assert_eq!(stop_ops_after[0].0, stop_ops[0].0);
    let (_, migratable_desired_after) = vm_power_states(&fixture.pool, "vm-a").await;
    assert_eq!(migratable_desired_after, "Running");

    // The preflight-clean migratable VM still evacuates through the plan with
    // a Core migration, not a stop.
    let rehome = NodeRehomeService::new(fixture.service());
    let report = rehome
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("drive tick");
    assert!(report.driven_entries >= 1, "{report:?}");
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-a").await.state,
        "Migrating"
    );
    let migration_vms: Vec<String> =
        sqlx::query_scalar("SELECT vm_id FROM migrations ORDER BY vm_id")
            .fetch_all(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(migration_vms, vec!["vm-a".to_string()]);
    assert_eq!(operation_rows_for(&fixture.pool, "StopVm").await.len(), 1);
    fixture.stop();
}

#[tokio::test]
async fn missing_migration_capability_capacity_and_health_fail_closed() {
    // Missing migration network config: fail closed, no legacy fallback.
    let no_cidr = RehomeFixture::new().await;
    match no_cidr
        .service_without_migration_cidr()
        .drain_node(drain_request("node-a", "op-drain-no-cidr", false), None)
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    let no_cidr_plan = plans_for_node(&no_cidr.pool, "node-a").await.remove(0);
    let entry = entry_for(&no_cidr.pool, &no_cidr_plan.plan_id, "vm-a").await;
    assert_eq!(entry.state, "Blocked");
    assert_eq!(
        entry.refusal_code.as_deref(),
        Some("MIGRATION_NETWORK_UNISOLATED")
    );
    assert_eq!(
        operation_status(
            &no_cidr.pool,
            no_cidr_plan.operation_id.as_deref().expect("drain op")
        )
        .await,
        ("Failed".to_string(), Some("DRAIN_BLOCKED".to_string()))
    );
    vm_is_still_running(&no_cidr.pool, "vm-a").await;
    assert_eq!(
        count_rows(&no_cidr.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert!(operation_rows_for(&no_cidr.pool, "StopVm").await.is_empty());
    no_cidr.stop();

    // Missing migration capability/config with allow_workload_stop=true keeps
    // the explicit StopVm path instead of a fake migration.
    let stop_allowed = RehomeFixture::new().await;
    let ack = stop_allowed
        .service_without_migration_cidr()
        .drain_node(drain_request("node-a", "op-drain-no-cidr-stop", true), None)
        .await
        .expect("explicit stop path accepted when migration config missing");
    assert_eq!(
        operation_status(
            &stop_allowed.pool,
            &ack.result.expect("ack result").operation_id
        )
        .await,
        ("Succeeded".to_string(), None)
    );
    let stop_plan = plans_for_node(&stop_allowed.pool, "node-a").await.remove(0);
    let stop_entry = entry_for(&stop_allowed.pool, &stop_plan.plan_id, "vm-a").await;
    assert_eq!(stop_entry.state, "Blocked");
    assert_eq!(
        stop_entry.refusal_code.as_deref(),
        Some("MIGRATION_NETWORK_UNISOLATED")
    );
    let stop_ops = operation_rows_for(&stop_allowed.pool, "StopVm").await;
    assert_eq!(stop_ops.len(), 1);
    assert_eq!(stop_ops[0].2.as_deref(), Some("vm-a"));
    assert_eq!(
        count_rows(&stop_allowed.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    stop_allowed.stop();

    // Destination capacity fail-closed.
    let capacity = RehomeFixture::new().await;
    sqlx::query("UPDATE node_inventory SET memory_bytes = ? WHERE node_id = 'node-b'")
        .bind(GIB)
        .execute(&capacity.pool)
        .await
        .unwrap();
    match capacity
        .service()
        .drain_node(drain_request("node-a", "op-drain-capacity", false), None)
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    let capacity_plan = plans_for_node(&capacity.pool, "node-a").await.remove(0);
    let capacity_entry = entry_for(&capacity.pool, &capacity_plan.plan_id, "vm-a").await;
    assert_eq!(capacity_entry.state, "Blocked");
    assert_eq!(
        capacity_entry.refusal_code.as_deref(),
        Some("MIGRATION_DEST_CAPACITY")
    );
    assert!(capacity_entry
        .refusal_reason
        .as_deref()
        .is_some_and(|reason| reason.contains("headroom")));
    vm_is_still_running(&capacity.pool, "vm-a").await;
    assert!(operation_rows_for(&capacity.pool, "StopVm")
        .await
        .is_empty());
    assert_eq!(
        count_rows(&capacity.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    capacity.stop();

    // Unhealthy destination fail-closed.
    let unhealthy = RehomeFixture::new().await;
    let stale = rfc(unhealthy.now_ms - 120_000);
    sqlx::query(
        "UPDATE node_observed_state \
            SET health_status = 'unhealthy', last_seen_at = ?, observed_at = ? \
          WHERE node_id = 'node-b'",
    )
    .bind(&stale)
    .bind(&stale)
    .execute(&unhealthy.pool)
    .await
    .unwrap();
    match unhealthy
        .service()
        .drain_node(drain_request("node-a", "op-drain-unhealthy", false), None)
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    let health_plan = plans_for_node(&unhealthy.pool, "node-a").await.remove(0);
    let health_entry = entry_for(&unhealthy.pool, &health_plan.plan_id, "vm-a").await;
    assert_eq!(health_entry.state, "Blocked");
    assert_eq!(
        health_entry.refusal_code.as_deref(),
        Some("MIGRATION_DEST_UNREACHABLE")
    );
    vm_is_still_running(&unhealthy.pool, "vm-a").await;
    assert!(operation_rows_for(&unhealthy.pool, "StopVm")
        .await
        .is_empty());
    assert_eq!(
        count_rows(&unhealthy.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    unhealthy.stop();
}

#[tokio::test]
async fn successful_evacuation_completes_plan_only_with_completed_proof_and_node_empty() {
    let fixture = RehomeFixture::new().await;
    let (plan_id, migration_id, _) = drive_bound_migration(&fixture, "op-drain-evac").await;

    // Mid-flight observation stays Migrating with no invented completion.
    let rehome = NodeRehomeService::new(fixture.service());
    let mid = rehome
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("mid observe");
    assert_eq!(mid.converged_entries, 0, "{mid:?}");
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-a").await.state,
        "Migrating"
    );
    assert_eq!(plan_by_id(&fixture.pool, &plan_id).await.state, "Active");

    mark_post_send_completed(&fixture.pool, &migration_id).await;
    // Migration completed but the VM is still placed on node-a: node-empty
    // proof must not be fabricated.
    let placed = rehome
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe completed migration still placed");
    assert_eq!(placed.completed_plans, 0, "{placed:?}");
    let completed_entry = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    assert_eq!(completed_entry.state, "Completed");
    assert_eq!(
        completed_entry.destination_node_id.as_deref(),
        Some("node-b")
    );
    assert_eq!(
        completed_entry.migration_id.as_deref(),
        Some(migration_id.as_str())
    );
    assert_eq!(plan_by_id(&fixture.pool, &plan_id).await.state, "Active");

    // Placement/handoff completion moves the VM off node-a.
    sqlx::query("UPDATE vms SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE vm_desired_state SET target_node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE vm_observed_state SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&fixture.pool)
        .await
        .unwrap();

    let completed = NodeRehomeService::new(fixture.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe after evacuation");
    assert_eq!(completed.completed_plans, 1, "{completed:?}");
    let plan = plan_by_id(&fixture.pool, &plan_id).await;
    assert_eq!(plan.state, "Completed");
    assert!(plan.node_empty_proof_observed_at_ms.is_some());
    let evidence: serde_json::Value = serde_json::from_str(
        plan.node_empty_proof_evidence_json
            .as_deref()
            .expect("proof evidence"),
    )
    .expect("proof JSON");
    assert_eq!(evidence["node_id"], "node-a");
    assert_eq!(evidence["may_run_workloads"], 0);
    assert_eq!(evidence["entries"][0]["state"], "Completed");
    let (desired, membership): (String, String) = sqlx::query_as(
        "SELECT nds.desired_state, n.membership_state \
           FROM node_desired_state nds JOIN nodes n ON n.node_id = nds.node_id \
          WHERE nds.node_id = 'node-a'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        desired, "Draining",
        "evacuation completion never auto-enters Maintenance"
    );
    assert_eq!(membership, "active");

    // Second observe is an idempotent no-op: no duplicate completion audit.
    let before = action_index(
        &collect_audit_rows(&fixture.pool).await,
        "node_rehome.plan_completed",
    )
    .len();
    assert_eq!(before, 1);
    NodeRehomeService::new(fixture.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("idempotent observe");
    let after = action_index(
        &collect_audit_rows(&fixture.pool).await,
        "node_rehome.plan_completed",
    )
    .len();
    assert_eq!(
        after, 1,
        "completed plan must not enqueue duplicate audit rows"
    );
    fixture.stop();
}

#[tokio::test]
async fn partial_failure_post_send_needs_attention_blocks_node_empty_and_scheduling() {
    let fixture = RehomeFixture::new().await;
    fixture.add_migratable_vm("vm-b").await;
    let ack = fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-partial", true), None)
        .await
        .expect("drain accepted");
    assert_eq!(
        operation_status(&fixture.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let plans = plans_for_node(&fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan_id = plans[0].plan_id.clone();
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-a").await.state,
        "Pending"
    );
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-b").await.state,
        "Pending"
    );

    let rehome = NodeRehomeService::new(fixture.service());
    let first = rehome
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("first drive tick");
    assert!(first.driven_entries >= 1, "{first:?}");
    let vm_a = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    assert_eq!(vm_a.state, "Migrating");
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-b").await.state,
        "Pending"
    );
    let migration_id = vm_a.migration_id.clone().expect("vm-a migration id");

    // Post-send failure with durable send/receiver markers is ambiguous and
    // must park the entry and plan NeedsAttention instead of rolling back.
    MigrationRepository::new(fixture.pool.clone())
        .mark_core_destination_receiver_ready(&migration_id)
        .await
        .unwrap();
    assert_eq!(
        MigrationRepository::new(fixture.pool.clone())
            .mark_core_send_invoked(&migration_id)
            .await
            .unwrap(),
        SendInvocation::Marked
    );
    set_migration_phase(
        &fixture.pool,
        &migration_id,
        "Failed",
        Some("simulated source failure after send"),
    )
    .await;
    let observed = rehome
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe post-send failure");
    assert!(observed.converged_entries >= 1, "{observed:?}");
    let vm_a = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    assert_eq!(vm_a.state, "NeedsAttention");
    assert_eq!(
        vm_a.refusal_code.as_deref(),
        Some("MIGRATION_POST_SEND_AMBIGUOUS")
    );
    let plan = plan_by_id(&fixture.pool, &plan_id).await;
    assert_eq!(plan.state, "NeedsAttention");
    assert!(plan.node_empty_proof_observed_at_ms.is_none());
    assert!(operation_rows_for(&fixture.pool, "StopVm").await.is_empty());

    // Explicit already-draining retry with allow_workload_stop=true must never
    // stop the post-send NeedsAttention VM or convert it to stop.
    fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-partial", true), None)
        .await
        .expect("idempotent already-draining retry");
    assert!(
        operation_rows_for(&fixture.pool, "StopVm").await.is_empty(),
        "post-send NeedsAttention must never be stopped by drain"
    );
    let (vm_a_runtime, vm_a_desired) = vm_power_states(&fixture.pool, "vm-a").await;
    assert_eq!(vm_a_runtime, "Running");
    assert_eq!(vm_a_desired, "Running");
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-b").await.state,
        "Pending"
    );
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );

    // The NeedsAttention plan blocks all further scheduling; vm-b is not
    // migrated and node-empty proof remains absent.
    let next = rehome
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("second drive tick");
    assert_eq!(next.driven_entries, 0, "{next:?}");
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-b").await.state,
        "Pending"
    );
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
    assert_eq!(
        plan_by_id(&fixture.pool, &plan_id).await.state,
        "NeedsAttention"
    );

    // Even forced maintenance is refused while NeedsAttention activity exists.
    match fixture
        .service()
        .enter_maintenance(
            maintenance_request("node-a", "op-maint-attention", true, "forced"),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-a").await.state,
        "NeedsAttention",
        "maintenance refusal never hides/cancels attention"
    );

    // Explicit inspection/resolution is audited atomically and truthfully:
    // the attention entry becomes Failed (never RolledBack/Completed) and the
    // plan stays NeedsAttention until separately resolved.
    let repo = NodeRehomeRepository::new(fixture.pool.clone());
    let attention_plan = plan_by_id(&fixture.pool, &plan_id).await;
    let attention_entry = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    let entry_audit = crate::node_rehome::rehome_audit(
        "node_rehome.entry_resolved",
        &plan_id,
        attention_plan.operation_id.as_deref(),
        Some(serde_json::json!({
            "node_id": "node-a",
            "plan_id": plan_id,
            "vm_id": "vm-a",
            "entry_state": "NeedsAttention",
            "reason": "operator inspected source VM",
            "generation": attention_entry.generation,
        })),
        AUDIT_OUTCOME_SUCCESS,
    );
    let resolved_entry = repo
        .resolve_entry_attention(
            &ResolveNodeRehomeEntryAttentionInput {
                plan_id: plan_id.clone(),
                vm_id: "vm-a".to_string(),
                expected_entry_generation: attention_entry.generation,
                expected_plan_generation: attention_plan.generation,
                reason: "operator inspected source VM".to_string(),
                actor: Some("operator".to_string()),
            },
            Some(&entry_audit),
        )
        .await
        .expect("resolve attention entry");
    assert_eq!(resolved_entry.entry.state, "Failed");
    assert_eq!(resolved_entry.plan.state, "NeedsAttention");
    let plan_audit = crate::node_rehome::rehome_audit(
        "node_rehome.plan_resolved",
        &plan_id,
        resolved_entry.plan.operation_id.as_deref(),
        Some(serde_json::json!({
            "node_id": "node-a",
            "plan_id": plan_id,
            "state": "Active",
            "reason": "operator inspected and resolved attention",
            "generation": resolved_entry.plan.generation,
        })),
        AUDIT_OUTCOME_SUCCESS,
    );
    let resolved_plan = repo
        .resolve_plan(
            &ResolveNodeRehomePlanInput {
                plan_id: plan_id.clone(),
                expected_state: NodeRehomePlanState::NeedsAttention,
                expected_generation: resolved_entry.plan.generation,
                reason: "operator inspected and resolved attention".to_string(),
                actor: Some("operator".to_string()),
            },
            Some(&plan_audit),
        )
        .await
        .expect("resolve plan");
    assert_eq!(resolved_plan.state, "Active");
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-a").await.state,
        "Failed"
    );
    let audits = collect_audit_rows(&fixture.pool).await;
    assert_rehome_audit_rows_allowlisted_and_unique(&audits);
    assert_eq!(action_index(&audits, "node_rehome.entry_resolved").len(), 1);
    assert_eq!(action_index(&audits, "node_rehome.plan_resolved").len(), 1);
    fixture.stop();
}

#[tokio::test]
async fn cancel_before_and_after_send_preserves_migrating_and_attention_truthfully() {
    // Before send: plan cancellation preserves Migrating; migration cancel is
    // requested, and pre-send failure converges to RolledBack without stops.
    let pre_send = RehomeFixture::new().await;
    let (pre_plan_id, pre_migration_id, _) =
        drive_bound_migration(&pre_send, "op-drain-cancel-pre").await;
    assert_eq!(
        crate::migration::request_migration_cancel(&pre_send.pool, &pre_migration_id)
            .await
            .expect("request pre-send cancel"),
        crate::migration::CancelMigrationOutcome::Requested
    );
    let pre_migration = MigrationRepository::new(pre_send.pool.clone())
        .get(&pre_migration_id)
        .await
        .unwrap()
        .expect("migration");
    assert_eq!(pre_migration.core_cancel_state, "requested");

    let cancelled = cancel_plan_explicit(
        &pre_send.pool,
        &pre_plan_id,
        "operator cancelled before send",
        "node_rehome.plan_cancelled",
    )
    .await;
    assert_eq!(cancelled.state, "Cancelled");
    let preserved = entry_for(&pre_send.pool, &pre_plan_id, "vm-a").await;
    assert_eq!(
        preserved.state, "Migrating",
        "cancel_plan must preserve a bound Migrating entry"
    );

    set_migration_phase(
        &pre_send.pool,
        &pre_migration_id,
        "RolledBack",
        Some("cancelled before send"),
    )
    .await;
    NodeRehomeService::new(pre_send.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe pre-send rollback");
    let rolled = entry_for(&pre_send.pool, &pre_plan_id, "vm-a").await;
    assert_eq!(rolled.state, "RolledBack");
    assert_eq!(
        plan_by_id(&pre_send.pool, &pre_plan_id).await.state,
        "Cancelled"
    );
    assert!(operation_rows_for(&pre_send.pool, "StopVm")
        .await
        .is_empty());
    let (runtime, desired) = vm_power_states(&pre_send.pool, "vm-a").await;
    assert_eq!(runtime, "Running");
    assert_eq!(desired, "Running", "cancel never auto-converts to StopVm");
    let audits = collect_audit_rows(&pre_send.pool).await;
    assert_rehome_audit_rows_allowlisted_and_unique(&audits);
    assert_eq!(action_index(&audits, "node_rehome.plan_cancelled").len(), 1);
    pre_send.stop();

    // After send: Core cancel is parked needs_attention; entry/plan converge
    // NeedsAttention and explicit plan cancel preserves that state.
    let post_send = RehomeFixture::new().await;
    let (post_plan_id, post_migration_id, _) =
        drive_bound_migration(&post_send, "op-drain-cancel-post").await;
    MigrationRepository::new(post_send.pool.clone())
        .mark_core_destination_receiver_ready(&post_migration_id)
        .await
        .expect("mark receiver ready");
    assert_eq!(
        crate::migration::request_migration_cancel(&post_send.pool, &post_migration_id)
            .await
            .expect("request post-send cancel"),
        crate::migration::CancelMigrationOutcome::Requested
    );
    let post_migration = MigrationRepository::new(post_send.pool.clone())
        .get(&post_migration_id)
        .await
        .unwrap()
        .expect("migration");
    assert_eq!(post_migration.core_cancel_state, "needs_attention");

    let observed = NodeRehomeService::new(post_send.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe post-send cancel");
    assert!(observed.converged_entries >= 1, "{observed:?}");
    let attention = entry_for(&post_send.pool, &post_plan_id, "vm-a").await;
    assert_eq!(attention.state, "NeedsAttention");
    assert_eq!(
        attention.refusal_code.as_deref(),
        Some("MIGRATION_CANCEL_OR_CLEANUP_ATTENTION")
    );
    assert_eq!(
        plan_by_id(&post_send.pool, &post_plan_id).await.state,
        "NeedsAttention"
    );

    let cancelled = cancel_plan_explicit(
        &post_send.pool,
        &post_plan_id,
        "operator cancelled after send",
        "node_rehome.plan_cancelled",
    )
    .await;
    assert_eq!(cancelled.state, "Cancelled");
    assert_eq!(
        entry_for(&post_send.pool, &post_plan_id, "vm-a")
            .await
            .state,
        "NeedsAttention",
        "post-send attention is preserved, never auto-rolled-back or stopped"
    );
    assert!(operation_rows_for(&post_send.pool, "StopVm")
        .await
        .is_empty());
    let (runtime, desired) = vm_power_states(&post_send.pool, "vm-a").await;
    assert_eq!(runtime, "Running");
    assert_eq!(desired, "Running");
    post_send.stop();
}

#[tokio::test]
async fn control_plane_restart_and_reaper_converge_interrupted_preflight_and_bindings() {
    // Interrupted Preflighting reservation with no migration is deterministically
    // blocked instead of left dangling.
    let interrupted = RehomeFixture::new().await;
    let ack = interrupted
        .service()
        .drain_node(drain_request("node-a", "op-drain-interrupted", false), None)
        .await
        .expect("drain accepted");
    assert_eq!(
        operation_status(&interrupted.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let interrupted_plan = plans_for_node(&interrupted.pool, "node-a").await.remove(0);
    let repo = NodeRehomeRepository::new(interrupted.pool.clone());
    let pending = entry_for(&interrupted.pool, &interrupted_plan.plan_id, "vm-a").await;
    repo.start_entry_preflight(
        &StartNodeRehomeEntryPreflightInput {
            plan_id: interrupted_plan.plan_id.clone(),
            vm_id: "vm-a".to_string(),
            expected_generation: pending.generation,
            actor: Some("test".to_string()),
        },
        None,
    )
    .await
    .expect("reserve preflighting");
    assert_eq!(
        entry_for(&interrupted.pool, &interrupted_plan.plan_id, "vm-a")
            .await
            .state,
        "Preflighting"
    );

    let report = NodeRehomeService::new(interrupted.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("fresh service observe");
    assert!(report.blocked_entries >= 1, "{report:?}");
    let blocked = entry_for(&interrupted.pool, &interrupted_plan.plan_id, "vm-a").await;
    assert_eq!(blocked.state, "Blocked");
    assert_eq!(
        blocked.refusal_code.as_deref(),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    assert_eq!(
        plan_by_id(&interrupted.pool, &interrupted_plan.plan_id)
            .await
            .state,
        "Active"
    );
    assert_eq!(
        count_rows(&interrupted.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    let audits = collect_audit_rows(&interrupted.pool).await;
    assert_eq!(
        action_index(&audits, "node_rehome.preflight_interrupted").len(),
        1
    );
    interrupted.stop();

    // Interrupted binding: the deterministic Core migration exists but the
    // entry is still Preflighting after restart; a fresh service binds exact
    // persisted fences without creating a duplicate migration.
    let unbound = RehomeFixture::new().await;
    let ack = unbound
        .service()
        .drain_node(drain_request("node-a", "op-drain-unbound", false), None)
        .await
        .expect("drain accepted");
    assert_eq!(
        operation_status(&unbound.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let unbound_plan = plans_for_node(&unbound.pool, "node-a").await.remove(0);
    let repo = NodeRehomeRepository::new(unbound.pool.clone());
    let pending = entry_for(&unbound.pool, &unbound_plan.plan_id, "vm-a").await;
    let preflighting = repo
        .start_entry_preflight(
            &StartNodeRehomeEntryPreflightInput {
                plan_id: unbound_plan.plan_id.clone(),
                vm_id: "vm-a".to_string(),
                expected_generation: pending.generation,
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("reserve preflighting");
    let deterministic_op = crate::node_rehome::deterministic_migration_operation_id(
        &unbound_plan.plan_id,
        "vm-a",
        preflighting.generation,
    );
    let meta = proto::RequestMeta {
        operation_id: format!(
            "node-rehome:{}:vm-a:g{}",
            unbound_plan.plan_id, preflighting.generation
        ),
        requested_by: "operator".to_string(),
        target_node_id: String::new(),
        desired_state_version: DESIRED_GENERATION_AUTO.to_string(),
        request_unix_ms: chv_common::now_unix_ms(),
    };
    let admitted = unbound
        .service()
        .admit_rehome_core_migration(
            &meta,
            NodeId::new("node-a").unwrap(),
            &ResourceId::new("vm-a".to_string()).unwrap(),
            "node-a",
            "node-b",
            deterministic_op.clone(),
            "source=node-a:dest=node-b:mode=shared_storage_memory".to_string(),
            None,
        )
        .await
        .expect("admit unbound migration");
    assert_eq!(admitted.migration_id, format!("mig-{deterministic_op}"));
    let before_bind = entry_for(&unbound.pool, &unbound_plan.plan_id, "vm-a").await;
    assert_eq!(before_bind.state, "Preflighting");
    assert!(before_bind.migration_id.is_none());

    let reconcile = NodeRehomeService::new(unbound.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("fresh service reconcile binding");
    assert!(reconcile.reconciled_bindings >= 1, "{reconcile:?}");
    let bound = entry_for(&unbound.pool, &unbound_plan.plan_id, "vm-a").await;
    assert_eq!(bound.state, "Migrating");
    assert_eq!(
        bound.migration_id.as_deref(),
        Some(admitted.migration_id.as_str())
    );
    let migration = MigrationRepository::new(unbound.pool.clone())
        .get(&admitted.migration_id)
        .await
        .unwrap()
        .expect("migration");
    assert_eq!(
        bound.placement_generation,
        migration.core_placement_generation
    );
    assert_eq!(
        bound.source_expected_vm_version,
        migration.source_expected_vm_version
    );
    assert_eq!(
        bound.destination_expected_vm_version,
        migration.destination_expected_vm_version
    );
    assert_eq!(bound.handoff_epoch, migration.core_handoff_epoch);
    assert_eq!(
        count_rows(&unbound.pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );

    // Restart drive tick does not duplicate the already-bound migration.
    let redrive = NodeRehomeService::new(unbound.service())
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("restart drive tick");
    assert_eq!(redrive.driven_entries, 0, "{redrive:?}");
    assert_eq!(
        count_rows(&unbound.pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );

    // Pre-send failure after restart converges to RolledBack truthfully.
    set_migration_phase(
        &unbound.pool,
        &admitted.migration_id,
        "Failed",
        Some("pre-send failure"),
    )
    .await;
    let converged = NodeRehomeService::new(unbound.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe pre-send failure");
    assert!(converged.converged_entries >= 1, "{converged:?}");
    let rolled = entry_for(&unbound.pool, &unbound_plan.plan_id, "vm-a").await;
    assert_eq!(rolled.state, "RolledBack");
    assert_eq!(
        plan_by_id(&unbound.pool, &unbound_plan.plan_id).await.state,
        "Active"
    );
    unbound.stop();
}

#[tokio::test]
async fn no_auto_evacuation_on_node_health_failure_and_no_ha_or_auto_failover_claim() {
    // This lane is single-node evacuation for an explicit DrainNode request.
    // It makes no HA or automatic failover claim: loss of node health alone
    // must never create a re-home plan, migrate, or stop a workload.
    let fixture = RehomeFixture::new().await;
    let stale = rfc(fixture.now_ms - 180_000);
    sqlx::query(
        "UPDATE node_observed_state \
            SET health_status = 'unhealthy', last_seen_at = ?, observed_at = ? \
          WHERE node_id = 'node-a'",
    )
    .bind(&stale)
    .bind(&stale)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let rehome = NodeRehomeService::new(fixture.service());
    for _ in 0..2 {
        let report = rehome
            .drive_plans(chv_common::now_unix_ms())
            .await
            .expect("drive tick on unhealthy node");
        assert_eq!(report.driven_entries, 0, "{report:?}");
        assert_eq!(report.observed_entries, 0, "{report:?}");
    }
    assert!(plans_for_node(&fixture.pool, "node-a").await.is_empty());
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert!(operation_rows_for(&fixture.pool, "DrainNode")
        .await
        .is_empty());
    assert!(operation_rows_for(&fixture.pool, "StopVm").await.is_empty());
    let (desired, membership): (String, String) = sqlx::query_as(
        "SELECT nds.desired_state, n.membership_state \
           FROM node_desired_state nds JOIN nodes n ON n.node_id = nds.node_id \
          WHERE nds.node_id = 'node-a'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(desired, "TenantReady");
    assert_eq!(membership, "active");
    vm_is_still_running(&fixture.pool, "vm-a").await;

    // Health loss only fails an explicit drain closed; it never triggers
    // automatic evacuation or a legacy fallback.
    match fixture
        .service()
        .drain_node(
            drain_request("node-a", "op-drain-unhealthy-source", false),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    let plan = plans_for_node(&fixture.pool, "node-a").await.remove(0);
    let entry = entry_for(&fixture.pool, &plan.plan_id, "vm-a").await;
    assert_eq!(entry.state, "Blocked");
    assert_eq!(
        entry.refusal_code.as_deref(),
        Some("MIGRATION_SOURCE_UNREACHABLE")
    );
    assert_eq!(
        count_rows(&fixture.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert!(operation_rows_for(&fixture.pool, "StopVm").await.is_empty());
    vm_is_still_running(&fixture.pool, "vm-a").await;
    fixture.stop();
}

#[tokio::test]
async fn unresolved_drain_context_conflicts_truthfully_and_replays_idempotently() {
    let fixture = RehomeFixture::new().await;
    fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-context", false), None)
        .await
        .expect("drain accepted");
    let plans = plans_for_node(&fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 1);
    let plan_id = plans[0].plan_id.clone();

    // Different allow_workload_stop refuses as immutable context conflict.
    match fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-context", true), None)
        .await
    {
        Err(crate::ControlPlaneServiceError::Conflict(message)) => {
            assert!(
                message.contains("different immutable drain context"),
                "{message}"
            );
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    // Different target refuses as immutable context conflict.
    match fixture
        .service()
        .drain_node(
            drain_request_with_target("node-a", "op-drain-context", "node-b", false),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::Conflict(message)) => {
            assert!(
                message.contains("different immutable drain context"),
                "{message}"
            );
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    // Different operation identity does not silently reuse the unresolved plan.
    match fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-other", false), None)
        .await
    {
        Err(crate::ControlPlaneServiceError::Conflict(message)) => {
            assert!(
                message.contains("different drain request operation"),
                "{message}"
            );
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(plans_for_node(&fixture.pool, "node-a").await.len(), 1);
    assert_eq!(plan_by_id(&fixture.pool, &plan_id).await.state, "Active");

    // Matching context/operation replay is idempotent and reuses the plan.
    fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-context", false), None)
        .await
        .expect("idempotent context replay");
    assert_eq!(plans_for_node(&fixture.pool, "node-a").await.len(), 1);
    assert_eq!(plan_by_id(&fixture.pool, &plan_id).await.state, "Active");

    // Conflicting target against a terminal plan still lets a later explicit
    // drain with a fresh operation id create a new plan.
    let cancel_fixture = RehomeFixture::new().await;
    cancel_fixture
        .service()
        .drain_node(drain_request("node-a", "op-drain-terminal", false), None)
        .await
        .expect("drain accepted");
    let terminal_plan = plans_for_node(&cancel_fixture.pool, "node-a")
        .await
        .remove(0);
    cancel_plan_explicit(
        &cancel_fixture.pool,
        &terminal_plan.plan_id,
        "explicit cancel",
        "node_rehome.plan_cancelled",
    )
    .await;
    let later = cancel_fixture
        .service()
        .drain_node(
            drain_request_with_target("node-a", "op-drain-later", "node-b", false),
            None,
        )
        .await
        .expect("terminal plan permits later explicit drain");
    assert_eq!(
        operation_status(&cancel_fixture.pool, &later.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let plans = plans_for_node(&cancel_fixture.pool, "node-a").await;
    assert_eq!(plans.len(), 2);
    assert_ne!(plans[0].plan_id, plans[1].plan_id);

    fixture.stop();
    cancel_fixture.stop();
}

#[tokio::test]
async fn enter_maintenance_force_gates_and_preserves_reason_for_core_and_legacy() {
    // Core-managed workload node without re-home activity: no-force blocked,
    // empty force reason rejected, forced entry records reason and audit.
    let core = RehomeFixture::new().await;
    match core
        .service()
        .enter_maintenance(
            maintenance_request("node-a", "op-maint-noforce", false, "upgrade"),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    match core
        .service()
        .enter_maintenance(
            maintenance_request("node-a", "op-maint-empty", true, "  "),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::InvalidArgument(_)) => {}
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    let ack = core
        .service()
        .enter_maintenance(
            maintenance_request("node-a", "op-maint-force", true, "hardware swap"),
            None,
        )
        .await
        .expect("forced maintenance with reason");
    assert_eq!(
        operation_status(&core.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let (desired, reason, membership): (String, Option<String>, String) = sqlx::query_as(
        "SELECT nds.desired_state, nds.state_reason, n.membership_state \
           FROM node_desired_state nds JOIN nodes n ON n.node_id = nds.node_id \
          WHERE nds.node_id = 'node-a'",
    )
    .fetch_one(&core.pool)
    .await
    .unwrap();
    assert_eq!(desired, "Maintenance");
    assert_eq!(reason.as_deref(), Some("hardware swap"));
    assert_eq!(membership, "maintenance");
    assert!(plans_for_node(&core.pool, "node-a").await.is_empty());
    assert_eq!(
        count_rows(&core.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert!(operation_rows_for(&core.pool, "StopVm").await.is_empty());
    let audits = collect_audit_rows(&core.pool).await;
    assert_rehome_audit_rows_allowlisted_and_unique(&audits);
    let maint = action_index(&audits, "node_rehome.maintenance_entered");
    assert_eq!(maint.len(), 1);
    assert_eq!(maint[0].metadata["node_id"], "node-a");
    assert_eq!(maint[0].metadata["desired_state"], "Maintenance");
    assert_eq!(maint[0].metadata["force"], true);
    assert_eq!(maint[0].metadata["reason"], "hardware swap");
    core.stop();

    // Unresolved plan blocks force and no-force maintenance and never
    // migrates/stops/cancels it.
    let unresolved = RehomeFixture::new().await;
    unresolved
        .service()
        .drain_node(drain_request("node-a", "op-maint-plan-drain", false), None)
        .await
        .expect("drain accepted");
    let plan = plans_for_node(&unresolved.pool, "node-a").await.remove(0);
    for force in [false, true] {
        match unresolved
            .service()
            .enter_maintenance(
                maintenance_request(
                    "node-a",
                    if force {
                        "op-maint-plan-force"
                    } else {
                        "op-maint-plan-noforce"
                    },
                    force,
                    "operator maintenance",
                ),
                None,
            )
            .await
        {
            Err(crate::ControlPlaneServiceError::ClusterApi {
                status: 409, code, ..
            }) if code == "DRAIN_BLOCKED" => {}
            other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
        }
    }
    let after_plan = plan_by_id(&unresolved.pool, &plan.plan_id).await;
    assert_eq!(after_plan.state, "Active");
    assert_eq!(
        entry_for(&unresolved.pool, &plan.plan_id, "vm-a")
            .await
            .state,
        "Pending"
    );
    let desired: String =
        sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = 'node-a'")
            .fetch_one(&unresolved.pool)
            .await
            .unwrap();
    assert_eq!(desired, "Draining");
    assert!(operation_rows_for(&unresolved.pool, "StopVm")
        .await
        .is_empty());
    assert_eq!(
        count_rows(&unresolved.pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    unresolved.stop();

    // Cancelled plan whose bound migration is still active still blocks forced
    // maintenance: force never hides or cancels in-flight migration activity.
    let active = RehomeFixture::new().await;
    let (active_plan_id, active_migration_id, _) =
        drive_bound_migration(&active, "op-maint-active-migration").await;
    cancel_plan_explicit(
        &active.pool,
        &active_plan_id,
        "cancel plan while migration active",
        "node_rehome.plan_cancelled",
    )
    .await;
    match active
        .service()
        .enter_maintenance(
            maintenance_request(
                "node-a",
                "op-maint-active-force",
                true,
                "forced while migrating",
            ),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
    }
    assert_eq!(
        entry_for(&active.pool, &active_plan_id, "vm-a").await.state,
        "Migrating"
    );
    let migration = MigrationRepository::new(active.pool.clone())
        .get(&active_migration_id)
        .await
        .unwrap()
        .expect("migration still present");
    assert_eq!(migration.phase, "PreflightPassed");
    let desired: String =
        sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = 'node-a'")
            .fetch_one(&active.pool)
            .await
            .unwrap();
    assert_eq!(desired, "Draining");
    active.stop();

    // Missing authority (legacy) behavior is unchanged: no re-home plan or
    // core maintenance audit row is created.
    let legacy = RehomeFixture::new().await;
    sqlx::query("UPDATE node_inventory SET authority_mode = NULL WHERE node_id = 'node-a'")
        .execute(&legacy.pool)
        .await
        .unwrap();
    match legacy
        .service()
        .drain_node(drain_request("node-a", "op-legacy-drain", false), None)
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected legacy 409 DRAIN_BLOCKED, got {other:?}"),
    }
    assert!(plans_for_node(&legacy.pool, "node-a").await.is_empty());
    match legacy
        .service()
        .enter_maintenance(
            maintenance_request("node-a", "op-legacy-noforce", false, "upgrade"),
            None,
        )
        .await
    {
        Err(crate::ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected legacy 409 DRAIN_BLOCKED, got {other:?}"),
    }
    let ack = legacy
        .service()
        .enter_maintenance(
            maintenance_request("node-a", "op-legacy-force", true, "legacy forced upgrade"),
            None,
        )
        .await
        .expect("legacy forced maintenance unchanged");
    assert_eq!(
        operation_status(&legacy.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let (desired, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT desired_state, state_reason FROM node_desired_state WHERE node_id = 'node-a'",
    )
    .fetch_one(&legacy.pool)
    .await
    .unwrap();
    assert_eq!(desired, "Maintenance");
    assert_eq!(reason.as_deref(), Some("legacy forced upgrade"));
    let legacy_audits = collect_audit_rows(&legacy.pool).await;
    assert!(action_index(&legacy_audits, "node_rehome.maintenance_entered").is_empty());
    assert!(plans_for_node(&legacy.pool, "node-a").await.is_empty());
    legacy.stop();
}

#[tokio::test]
async fn audit_outbox_is_allowlisted_unique_and_metrics_use_canonical_names() {
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    metrics::set_global_recorder(recorder).expect("install test metrics recorder");

    let fixture = RehomeFixture::new().await;
    let request = drain_request_with_target("node-a", "op-drain-audit", "node-b", false);
    let service = fixture.service();
    let ack = service
        .drain_node(request.clone(), None)
        .await
        .expect("drain accepted");
    assert_eq!(
        operation_status(&fixture.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let rehome = NodeRehomeService::new(fixture.service());
    let report = rehome
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("drive tick");
    assert!(report.driven_entries >= 1, "{report:?}");

    let rows = collect_audit_rows(&fixture.pool).await;
    assert_rehome_audit_rows_allowlisted_and_unique(&rows);
    let plan_requested = action_index(&rows, "node_rehome.plan_requested");
    assert_eq!(plan_requested.len(), 1);
    assert_eq!(plan_requested[0].metadata["node_id"], "node-a");
    assert_eq!(plan_requested[0].metadata["target_node_id"], "node-b");
    assert_eq!(plan_requested[0].metadata["allow_workload_stop"], false);
    assert_eq!(
        plan_requested[0].resource_id.as_deref(),
        Some(plan_requested[0].metadata["plan_id"].as_str().unwrap())
    );
    assert!(plan_requested[0].operation_id.is_some());
    assert_eq!(plan_requested[0].outcome, "success");
    assert_eq!(action_index(&rows, "node_rehome.entry_added").len(), 1);
    assert_eq!(action_index(&rows, "node_rehome.drain_started").len(), 1);
    assert_eq!(
        action_index(&rows, "node_rehome.preflight_started").len(),
        1
    );
    let admitted = action_index(&rows, "node_rehome.migration_admitted");
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].metadata["vm_id"], "vm-a");
    assert_eq!(admitted[0].metadata["destination_node_id"], "node-b");
    let bound = action_index(&rows, "node_rehome.bind_migration");
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0].metadata["vm_id"], "vm-a");
    assert_eq!(bound[0].metadata["destination_node_id"], "node-b");
    assert!(
        bound[0].metadata["placement_generation"]
            .as_i64()
            .unwrap_or(0)
            > 0
    );
    assert!(!format!("{rows:?}").contains("top-secret"));

    // Service-generated audit rows redact non-allowlisted keys and keep the
    // allowlisted reason.
    let redacted = crate::node_rehome::rehome_audit(
        "node_rehome.audit_redaction_probe",
        "node-a",
        Some("op-redaction"),
        Some(serde_json::json!({
            "reason": "kept reason",
            "force": true,
            "secret_token": "top-secret",
            "authorization": "Bearer top-secret",
        })),
        AUDIT_OUTCOME_SUCCESS,
    );
    let metadata: serde_json::Value =
        serde_json::from_str(&redacted.payload.metadata).expect("redacted metadata JSON");
    assert_eq!(metadata["reason"], "kept reason");
    assert_eq!(metadata["force"], true);
    assert!(metadata.get("secret_token").is_none());
    assert!(metadata.get("authorization").is_none());
    assert!(!redacted.payload.metadata.contains("top-secret"));

    // Idempotent already-draining retry is a schema-level no-op: no duplicate
    // audit/outbox enqueue.
    let count_before = rows.len();
    service
        .drain_node(request, None)
        .await
        .expect("idempotent retry");
    let rows_after = collect_audit_rows(&fixture.pool).await;
    assert_eq!(
        rows_after.len(),
        count_before,
        "idempotent no-op enqueued audit"
    );
    assert_rehome_audit_rows_allowlisted_and_unique(&rows_after);

    // Success is recorded only when the plan completes with fresh node-empty
    // proof, not at DrainNode acceptance or migration admission.
    let plan_id = plan_requested[0].metadata["plan_id"]
        .as_str()
        .expect("plan id")
        .to_string();
    let entry = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    let migration_id = entry.migration_id.expect("migration id");
    mark_post_send_completed(&fixture.pool, &migration_id).await;
    sqlx::query("UPDATE vms SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE vm_desired_state SET target_node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE vm_observed_state SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let completed = rehome
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("complete plan before metrics assertion");
    assert_eq!(completed.completed_plans, 1, "{completed:?}");
    assert_eq!(plan_by_id(&fixture.pool, &plan_id).await.state, "Completed");
    fixture.stop();

    // Canonical refusal and drain-result metrics are emitted.
    let refusal = RehomeFixture::without_lease().await;
    let _ = refusal
        .service()
        .drain_node(
            drain_request("node-a", "op-drain-audit-refusal", false),
            None,
        )
        .await;
    refusal.stop();

    let text = handle.render();
    assert!(
        rendered_metric_with_labels(
            &text,
            "chv_cluster_drain_duration_seconds",
            &[("result", "success")]
        ),
        "missing canonical drain success metric:\n{text}"
    );
    assert!(
        rendered_metric_with_labels(
            &text,
            "chv_cluster_drain_duration_seconds",
            &[("result", "blocked")]
        ),
        "missing canonical drain blocked metric:\n{text}"
    );
    assert!(
        rendered_metric_with_labels(
            &text,
            "chv_migration_preflight_refusal_total",
            &[("code", "MIGRATION_LEASE_CONFLICT")]
        ),
        "missing canonical preflight refusal metric:\n{text}"
    );
    assert!(
        !text.contains("chv_rehome_"),
        "must not invent parallel re-home metric names:\n{text}"
    );
    assert!(
        !text.contains("chv_drain_blocked_vms"),
        "no invented drain-blocked VM metric in this lane:\n{text}"
    );
}

#[tokio::test]
async fn observe_outcomes_propagates_store_errors_instead_of_swallowing_them() {
    let fixture = RehomeFixture::new().await;
    let (plan_id, migration_id, _) =
        drive_bound_migration(&fixture, "op-drain-observe-store-error").await;
    set_migration_phase(
        &fixture.pool,
        &migration_id,
        "Failed",
        Some("injected failure"),
    )
    .await;
    sqlx::query(
        "CREATE TRIGGER inject_observe_error \
         BEFORE UPDATE ON node_rehome_plan_entries \
         WHEN OLD.vm_id = 'vm-a' \
         BEGIN SELECT RAISE(ABORT, 'injected observe update failure'); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("install failure trigger");

    let rehome = NodeRehomeService::new(fixture.service());
    let error = rehome
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect_err("store error must propagate out of observe_outcomes");
    assert!(
        error
            .to_string()
            .contains("injected observe update failure"),
        "unexpected error: {error}"
    );
    assert_eq!(
        entry_for(&fixture.pool, &plan_id, "vm-a").await.state,
        "Migrating",
        "failed convergence must not be reported as successful"
    );

    sqlx::query("DROP TRIGGER inject_observe_error")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let recovered = rehome
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe succeeds once store failure is removed");
    assert_eq!(recovered.converged_entries, 1, "{recovered:?}");
    let entry = entry_for(&fixture.pool, &plan_id, "vm-a").await;
    assert_eq!(entry.state, "RolledBack");
    assert_eq!(entry.refusal_code, None);
    fixture.stop();
}

#[tokio::test]
async fn observe_outcomes_processes_each_actionable_entry_once_when_updates_span_pages() {
    let fixture = RehomeFixture::new().await;
    let repo = NodeRehomeRepository::new(fixture.pool.clone());
    let plan_id = "plan-stress-pagination";
    repo.create_or_reuse_plan(
        &CreateNodeRehomePlanInput {
            plan_id: plan_id.to_string(),
            node_id: "node-a".to_string(),
            target_node_id: Some("node-b".to_string()),
            allow_workload_stop: false,
            requested_by: Some("operator".to_string()),
            reason: Some("stress convergence pagination".to_string()),
            operation_id: Some("op-stress-plan".to_string()),
        },
        None,
    )
    .await
    .expect("create stress plan");

    // 501 actionable entries all carry the same old timestamp. The 500th entry
    // is Migrating with post-send failure evidence, so convergence mutates it
    // to NeedsAttention with `updated_at = now` during the first 500-row page.
    // The next page must not re-process that already-observed entry even though
    // its new timestamp sorts after the cursor.
    let old = "2024-01-01T00:00:00Z";
    let mut tx = fixture.pool.begin().await.expect("begin seed transaction");
    for index in 0..501 {
        let vm_id = format!("stress-vm-{index:04}");
        let migration_id = format!("mig-stress-{index:04}");
        let operation_id = format!("op-stress-mig-{index:04}");
        let migrating = index == 499;
        let entry_state = if migrating {
            "Migrating"
        } else {
            "NeedsAttention"
        };
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, 'node-a', ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(&mut *tx)
            .await
            .expect("seed stress vm");
        sqlx::query(
            r#"INSERT INTO operations (
                   operation_id, idempotency_key, resource_kind, resource_id,
                   operation_type, status, requested_at
               ) VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Accepted', ?)"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(&vm_id)
        .bind(old)
        .execute(&mut *tx)
        .await
        .expect("seed stress operation");
        sqlx::query(
            r#"INSERT INTO migrations (
                   migration_id, operation_id, vm_id, source_node_id,
                   destination_node_id, phase, mode, migration_lane,
                   source_expected_vm_version, destination_expected_vm_version,
                   core_placement_generation, core_handoff_epoch,
                   source_core_operation_id, destination_core_operation_id,
                   destination_receiver_ready_at, error_message, updated_at
               ) VALUES (
                   ?, ?, ?, 'node-a', 'node-b', 'Failed', 'shared_storage_memory', 'core',
                   7, 7, 3, 4, ?, ?, ?, 'stress post-send failure', ?
               )"#,
        )
        .bind(&migration_id)
        .bind(&operation_id)
        .bind(&vm_id)
        .bind(format!("src-{migration_id}"))
        .bind(format!("dst-{migration_id}"))
        .bind(old)
        .bind(old)
        .execute(&mut *tx)
        .await
        .expect("seed stress migration");
        let refusal_code = (!migrating).then_some("STRESS_ATTENTION");
        let refusal_reason = (!migrating).then_some("stress attention required");
        let error_message = (!migrating).then_some("stress attention required");
        sqlx::query(
            r#"INSERT INTO node_rehome_plan_entries (
                   plan_id, vm_id, state, destination_node_id, migration_id,
                   operation_id, placement_generation, source_expected_vm_version,
                   destination_expected_vm_version, handoff_epoch, refusal_code,
                   refusal_reason, error_message, created_at, updated_at, generation
               ) VALUES (?, ?, ?, 'node-b', ?, ?, 3, 7, 7, 4, ?, ?, ?, ?, ?, 1)"#,
        )
        .bind(plan_id)
        .bind(&vm_id)
        .bind(entry_state)
        .bind(&migration_id)
        .bind(&operation_id)
        .bind(refusal_code)
        .bind(refusal_reason)
        .bind(error_message)
        .bind(old)
        .bind(old)
        .execute(&mut *tx)
        .await
        .expect("seed stress entry");
    }
    tx.commit().await.expect("commit stress seed");

    let report = NodeRehomeService::new(fixture.service())
        .observe_outcomes(chv_common::now_unix_ms())
        .await
        .expect("observe stress fixture");
    assert_eq!(
        report.observed_entries, 501,
        "each unique actionable entry must be observed exactly once: {report:?}"
    );
    assert_eq!(report.converged_entries, 1, "{report:?}");
    assert_eq!(report.errors, 0, "{report:?}");
    let mutated = entry_for(&fixture.pool, plan_id, "stress-vm-0499").await;
    assert_eq!(mutated.state, "NeedsAttention");
    assert_eq!(
        entry_for(&fixture.pool, plan_id, "stress-vm-0500")
            .await
            .state,
        "NeedsAttention"
    );
    assert_eq!(
        plan_by_id(&fixture.pool, plan_id).await.state,
        "NeedsAttention"
    );
    fixture.stop();
}

#[tokio::test]
async fn drive_plans_isolates_per_plan_failure_counts_it_and_continues() {
    let fixture = RehomeFixture::new().await;
    let service = fixture.service();
    let ack = service
        .drain_node(
            drain_request_with_target("node-a", "op-drain-ok-plan", "node-b", false),
            None,
        )
        .await
        .expect("drain node-a accepted");
    assert_eq!(
        operation_status(&fixture.pool, &ack.result.unwrap().operation_id).await,
        ("Succeeded".to_string(), None)
    );
    let failed_plan = plans_for_node(&fixture.pool, "node-a").await.remove(0);

    // Add a second Active plan on node-b targeting the now-Draining node-a. Its
    // preflight will truthfully block, proving the loop still drove it after
    // the first plan failed.
    seed_vm(&fixture.pool, "vm-b", "node-b", fixture.now_ms).await;
    let repo = NodeRehomeRepository::new(fixture.pool.clone());
    repo.create_or_reuse_plan(
        &CreateNodeRehomePlanInput {
            plan_id: "plan-z-isolated-drive".to_string(),
            node_id: "node-b".to_string(),
            target_node_id: Some("node-a".to_string()),
            allow_workload_stop: false,
            requested_by: Some("operator".to_string()),
            reason: Some("explicit drain".to_string()),
            operation_id: Some("op-drain-ok-plan-b".to_string()),
        },
        None,
    )
    .await
    .expect("create second plan");
    repo.add_entry(
        &AddNodeRehomePlanEntryInput {
            plan_id: "plan-z-isolated-drive".to_string(),
            vm_id: "vm-b".to_string(),
            requested_by: Some("operator".to_string()),
        },
        None,
    )
    .await
    .expect("add second entry");

    sqlx::query(
        "CREATE TRIGGER inject_drive_error \
         BEFORE UPDATE ON node_rehome_plan_entries \
         WHEN OLD.vm_id = 'vm-a' \
         BEGIN SELECT RAISE(ABORT, 'injected drive update failure'); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("install drive failure trigger");

    let report = NodeRehomeService::new(fixture.service())
        .drive_plans(chv_common::now_unix_ms())
        .await
        .expect("per-plan failure must not fail the tick");
    assert_eq!(report.errors, 1, "{report:?}");
    assert!(report.driven_entries >= 1, "{report:?}");
    assert!(report.blocked_entries >= 1, "{report:?}");
    assert_eq!(
        entry_for(&fixture.pool, &failed_plan.plan_id, "vm-a")
            .await
            .state,
        "Pending",
        "failed plan update must remain truthful and retryable"
    );
    let other = entry_for(&fixture.pool, "plan-z-isolated-drive", "vm-b").await;
    assert_eq!(other.state, "Blocked");
    assert!(other.refusal_code.is_some());
    assert_eq!(
        plan_by_id(&fixture.pool, &failed_plan.plan_id).await.state,
        "Active"
    );
    fixture.stop();
}

#[test]
fn drain_success_metric_requires_verified_completion_measures_elapsed_and_is_not_duplicated() {
    let _ = local_metrics_runtime(|handle| async move {
        let fixture = RehomeFixture::new().await;
        let service = fixture.service();
        let ack = service
            .drain_node(
                drain_request_with_target("node-a", "op-metric-timing", "node-b", false),
                None,
            )
            .await
            .expect("drain accepted");
        assert_eq!(
            operation_status(&fixture.pool, &ack.result.unwrap().operation_id).await,
            ("Succeeded".to_string(), None)
        );
        let plans = plans_for_node(&fixture.pool, "node-a").await;
        assert_eq!(plans.len(), 1);
        let plan_id = plans[0].plan_id.clone();
        let after_accept = handle.render();
        assert!(
            !rendered_metric_with_labels(
                &after_accept,
                "chv_cluster_drain_duration_seconds",
                &[("result", "success")]
            ),
            "DrainNode acceptance with pending work must not record success:\n{after_accept}"
        );

        let rehome = NodeRehomeService::new(fixture.service());
        let report = rehome
            .drive_plans(chv_common::now_unix_ms())
            .await
            .expect("drive tick");
        assert!(report.driven_entries >= 1, "{report:?}");
        let entry = entry_for(&fixture.pool, &plan_id, "vm-a").await;
        let migration_id = entry.migration_id.expect("migration id");
        let after_admission = handle.render();
        assert!(
            !rendered_metric_with_labels(
                &after_admission,
                "chv_cluster_drain_duration_seconds",
                &[("result", "success")]
            ),
            "migration admission must not record drain success:\n{after_admission}"
        );

        // Plan.requested_at is persisted at RFC3339 second precision; wait past
        // one second so the completion sample must be a measured, nonzero
        // elapsed duration rather than a constant acceptance-time zero.
        tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
        mark_post_send_completed(&fixture.pool, &migration_id).await;
        sqlx::query("UPDATE vms SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE vm_desired_state SET target_node_id = 'node-b' WHERE vm_id = 'vm-a'")
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE vm_observed_state SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
            .execute(&fixture.pool)
            .await
            .unwrap();
        let completed = rehome
            .observe_outcomes(chv_common::now_unix_ms())
            .await
            .expect("complete plan");
        assert_eq!(completed.completed_plans, 1, "{completed:?}");
        assert_eq!(plan_by_id(&fixture.pool, &plan_id).await.state, "Completed");

        let text = handle.render();
        let count = rendered_metric_sample(
            &text,
            "chv_cluster_drain_duration_seconds_count",
            &[("result", "success")],
        )
        .expect("completion success sample");
        assert_eq!(count, 1.0, "one completion sample:\n{text}");
        let elapsed = rendered_metric_sample(
            &text,
            "chv_cluster_drain_duration_seconds_sum",
            &[("result", "success")],
        )
        .expect("completion elapsed sum");
        assert!(
            elapsed >= 1.0,
            "completion sample must carry measured elapsed duration, got {elapsed} in:\n{text}"
        );
        assert!(
            !rendered_metric_with_labels(
                &text,
                "chv_cluster_drain_duration_seconds",
                &[("result", "blocked")]
            ),
            "completed drain must not emit blocked label:\n{text}"
        );

        rehome
            .observe_outcomes(chv_common::now_unix_ms())
            .await
            .expect("idempotent observe");
        let replay_text = handle.render();
        assert_eq!(
            rendered_metric_sample(
                &replay_text,
                "chv_cluster_drain_duration_seconds_count",
                &[("result", "success")],
            ),
            Some(1.0),
            "idempotent replay must not add a duplicate success sample:\n{replay_text}"
        );
        assert_eq!(
            rendered_metric_sample(
                &replay_text,
                "chv_cluster_drain_duration_seconds_sum",
                &[("result", "success")],
            ),
            Some(elapsed),
            "idempotent replay must not change recorded duration:\n{replay_text}"
        );
        fixture.stop();
    });
}

#[test]
fn drain_metrics_are_truthful_for_pending_work_allow_stop_and_blocked_refusal() {
    let _ = local_metrics_runtime(|handle| async move {
        let fixture = RehomeFixture::new().await;
        let ack = fixture
            .service()
            .drain_node(
                drain_request_with_target("node-a", "op-metric-allow-stop-pending", "node-b", true),
                None,
            )
            .await
            .expect("allow_workload_stop accepted");
        assert_eq!(
            operation_status(&fixture.pool, &ack.result.unwrap().operation_id).await,
            ("Succeeded".to_string(), None)
        );
        let plans = plans_for_node(&fixture.pool, "node-a").await;
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].state, "Active");
        assert_eq!(
            entry_for(&fixture.pool, &plans[0].plan_id, "vm-a")
                .await
                .state,
            "Pending"
        );
        let pending_text = handle.render();
        assert!(
            !rendered_metric_with_labels(
                &pending_text,
                "chv_cluster_drain_duration_seconds",
                &[("result", "success")]
            ),
            "allow_workload_stop acceptance with pending work must not record success:\n{pending_text}"
        );
        fixture.stop();

        let refusal = RehomeFixture::without_lease().await;
        let refused = refusal
            .service()
            .drain_node(
                drain_request_with_target("node-a", "op-metric-blocked", "node-b", false),
                None,
            )
            .await;
        match refused {
            Err(crate::ControlPlaneServiceError::ClusterApi {
                status: 409, code, ..
            }) if code == "DRAIN_BLOCKED" => {}
            other => panic!("expected 409 DRAIN_BLOCKED, got {other:?}"),
        }
        let blocked_text = handle.render();
        assert_eq!(
            rendered_metric_sample(
                &blocked_text,
                "chv_cluster_drain_duration_seconds_count",
                &[("result", "blocked")],
            ),
            Some(1.0),
            "blocked refusal must emit exactly one blocked sample:\n{blocked_text}"
        );
        assert!(
            !rendered_metric_with_labels(
                &blocked_text,
                "chv_cluster_drain_duration_seconds",
                &[("result", "success")]
            ),
            "blocked refusal must never emit success:\n{blocked_text}"
        );
        refusal.stop();
    });
}

#[test]
fn no_workload_immediate_completion_records_one_accurate_success_sample() {
    let _ = local_metrics_runtime(|handle| async move {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let now_ms = chv_common::now_unix_ms();
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11", now_ms).await;
        let service = LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        )
        .with_migration_network_cidr(Some(cidr()))
        .with_migration_tls_policy(test_policy());
        let ack = service
            .drain_node(drain_request("node-a", "op-metric-empty", false), None)
            .await
            .expect("empty drain accepted");
        assert_eq!(
            operation_status(&pool, &ack.result.unwrap().operation_id).await,
            ("Succeeded".to_string(), None)
        );
        let plans = plans_for_node(&pool, "node-a").await;
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].state, "Completed");

        let text = handle.render();
        assert_eq!(
            rendered_metric_sample(
                &text,
                "chv_cluster_drain_duration_seconds_count",
                &[("result", "success")],
            ),
            Some(1.0),
            "immediate empty completion records one success sample:\n{text}"
        );
        let elapsed = rendered_metric_sample(
            &text,
            "chv_cluster_drain_duration_seconds_sum",
            &[("result", "success")],
        )
        .expect("immediate completion elapsed");
        assert!(
            (0.0..60.0).contains(&elapsed),
            "immediate completion elapsed must be accurate and bounded, got {elapsed}"
        );
        assert!(
            !rendered_metric_with_labels(
                &text,
                "chv_cluster_drain_duration_seconds",
                &[("result", "blocked")]
            ),
            "empty completion must not emit blocked:\n{text}"
        );

        NodeRehomeService::new(service)
            .observe_outcomes(chv_common::now_unix_ms())
            .await
            .expect("idempotent observe");
        let replay_text = handle.render();
        assert_eq!(
            rendered_metric_sample(
                &replay_text,
                "chv_cluster_drain_duration_seconds_count",
                &[("result", "success")],
            ),
            Some(1.0),
            "completed plan must not emit another success sample:\n{replay_text}"
        );
    });
}
