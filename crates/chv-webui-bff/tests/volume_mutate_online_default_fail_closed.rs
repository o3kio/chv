#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! ADR-053 O2a: a `MutationService` adapter that does not override the
//! additive online carrier must fail closed for online intent or an
//! attachment binding instead of silently dropping them, while offline
//! volume mutation keeps delegating unchanged.

use async_trait::async_trait;
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::BffError;
use chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse;

#[derive(Default)]
struct DefaultOnlineAdapter {
    offline_calls: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl MutationService for DefaultOnlineAdapter {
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
        volume_id: String,
        action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.offline_calls
            .lock()
            .unwrap()
            .push((volume_id.clone(), action));
        Ok(MutateVolumeResponse {
            accepted: true,
            task_id: "task-offline-default".into(),
            volume_id,
            summary: "offline default delegated".into(),
        })
    }

    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        unreachable!()
    }

    async fn restore_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        unreachable!()
    }

    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        unreachable!()
    }

    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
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

#[tokio::test]
async fn default_adapter_refuses_online_carrier_without_offline_delegation() {
    let adapter = DefaultOnlineAdapter::default();
    for (online, attachment_id) in [
        (true, Some("disk-online".to_string())),
        (true, None),
        (false, Some("disk-online".to_string())),
    ] {
        let error = adapter
            .mutate_volume_with_online_and_audit(
                "vol-1".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                online,
                attachment_id,
                "user-1".into(),
                None,
            )
            .await
            .expect_err("default adapter must fail closed");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 501);
                assert_eq!(code, "FEATURE_UNAVAILABLE");
                assert!(message.contains("online-volume-resize"));
            }
            other => panic!("expected FEATURE_UNAVAILABLE ClusterApi, got {other:?}"),
        }
    }
    assert!(
        adapter.offline_calls.lock().unwrap().is_empty(),
        "online carrier refusal must never fall back to offline delegation"
    );
}

#[tokio::test]
async fn default_adapter_keeps_offline_volume_mutation_delegating() {
    let adapter = DefaultOnlineAdapter::default();
    let response = adapter
        .mutate_volume_with_online_and_audit(
            "vol-offline".into(),
            "resize".into(),
            false,
            Some(2048),
            Some(1),
            None,
            false,
            None,
            "user-1".into(),
            None,
        )
        .await
        .expect("offline default path must keep delegating");
    assert!(response.accepted);
    let calls = adapter.offline_calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![("vol-offline".to_string(), "resize".to_string())]
    );
}
