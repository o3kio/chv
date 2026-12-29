use super::*;
use axum::body::Body;
use axum::http::Request;
use cellhv_core_operations::{AuthorityActor, AuthorityActorJoin, OperationService};
use cellhv_core_types::{HostId, HostIdentity};
use http_body_util::BodyExt;
use std::os::unix::fs::PermissionsExt;
use tower::ServiceExt;

fn service(dir: &tempfile::TempDir) -> OperationService {
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    OperationService::create_new(
        &dir.path().join("core.db"),
        &HostIdentity {
            id: HostId::new("host-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        },
    )
    .unwrap()
}
fn app(dir: &tempfile::TempDir) -> (Router, AuthorityActorJoin) {
    app_with_support(dir, false)
}
fn app_with_support(dir: &tempfile::TempDir, supported: bool) -> (Router, AuthorityActorJoin) {
    let mut service = service(dir);
    service.set_compute_reservation_support(supported);
    let (authority, owner) = AuthorityActor::spawn(service, 16).unwrap();
    (router(authority), owner)
}
async fn join_app(app: Router, owner: AuthorityActorJoin) {
    drop(app);
    owner.join().await.unwrap();
}
fn vm_request(request_id: &str, version: u64) -> serde_json::Value {
    serde_json::json!({"request_id":request_id,"definition":{
        "id":"vm-1","name":"vm-1","boot":{"kernel":"/kernel","firmware":null,"initial_disk":null},
        "compute":{"vcpus":1,"memory_bytes":1048576},"storage":[],"networks":[],
        "requested_power_state":"stopped","observed_power_state":"unknown","resource_version":version
    }})
}
async fn body_json(response: Response) -> serde_json::Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[tokio::test]
async fn contract_snapshot_is_exact_and_capabilities_are_false() {
    let contract: serde_json::Value = serde_json::from_str(CONTRACT_V1).unwrap();
    assert_eq!(contract["version"], 1);
    assert_eq!(contract["unknown_method_status"], 405);
    assert_eq!(
        contract["routes"],
        serde_json::json!([
            "GET /v1/host",
            "GET /v1/host/capabilities",
            "GET /v1/vms",
            "POST /v1/vms",
            "GET /v1/vms/{vm_id}",
            "PATCH /v1/vms/{vm_id}",
            "DELETE /v1/vms/{vm_id}",
            "POST /v1/vms/{vm_id}/actions/start",
            "POST /v1/vms/{vm_id}/actions/stop",
            "POST /v1/vms/{vm_id}/actions/reboot",
            "GET /v1/operations",
            "GET /v1/operations/{operation_id}",
            "GET /v1/events"
        ])
    );
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let response = app
        .clone()
        .oneshot(
            Request::get("/v1/host/capabilities")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let capabilities = body_json(response).await;
    assert_eq!(
        capabilities,
        serde_json::to_value(HostCapabilities::default()).unwrap()
    );
    assert_eq!(
        capabilities["live_update_vcpus"],
        serde_json::json!(false),
        "live vCPU resize is not qualified and must not be advertised"
    );
    assert_eq!(
        capabilities["live_update_memory"],
        serde_json::json!(false),
        "live memory resize is not qualified and must not be advertised"
    );
    join_app(app, owner).await;
}

#[tokio::test]
async fn definition_mutations_reject_invalid_request_ids_as_structured_400() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let mut invalid = vm_request("   ", 1);
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "create")
        .body(Body::from(serde_json::to_vec(&invalid).unwrap()))
        .unwrap();
    invalid["definition"]["resource_version"] = serde_json::json!(2);
    let update = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "update")
        .header("if-match", "\"1\"")
        .body(Body::from(serde_json::to_vec(&invalid).unwrap()))
        .unwrap();
    let delete = Request::delete("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "delete")
        .header("if-match", "\"1\"")
        .body(Body::from(r#"{"request_id":" "}"#))
        .unwrap();
    for request in [create, update, delete] {
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(response).await["code"], "invalid_request");
    }
    join_app(app, owner).await;
}

#[tokio::test]
async fn wrong_method_is_structured_405() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let response = app
        .clone()
        .oneshot(Request::put("/v1/host").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let body = body_json(response).await;
    assert_eq!(body["code"], "method_not_allowed");
    join_app(app, owner).await;
}

#[tokio::test]
async fn create_is_namespaced_durable_idempotent_and_readable() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let create = |request_id: &str| {
        Request::post("/v1/vms")
            .header("content-type", "application/json")
            .header("idempotency-key", "create-1")
            .body(Body::from(
                serde_json::to_vec(&vm_request(request_id, 1)).unwrap(),
            ))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(create("request-1"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let replay = app.clone().oneshot(create("ignored")).await.unwrap();
    let replay = body_json(replay).await;
    assert_eq!(replay["disposition"], "replay");
    assert_eq!(replay["operation_id"], "native:v1:request-1");
    for uri in [
        "/v1/vms/vm-1",
        "/v1/operations/native:v1:request-1",
        "/v1/events?after=0&limit=10",
    ] {
        assert_eq!(
            app.clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    join_app(app, owner).await;
}

#[tokio::test]
async fn lifecycle_validates_complete_request_before_unsupported_and_never_journals() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let action = |path: &str, key: Option<&str>, etag: Option<&str>, body: &str| {
        let mut request = Request::post(path).header("content-type", "application/json");
        if let Some(value) = key {
            request = request.header("idempotency-key", value);
        }
        if let Some(value) = etag {
            request = request.header("if-match", value);
        }
        request.body(Body::from(body.to_owned())).unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(action(
                "/v1/vms/%20/actions/start",
                Some("k"),
                Some("\"1\""),
                r#"{"request_id":"r"}"#
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone()
            .oneshot(action(
                "/v1/vms/vm-1/actions/start",
                None,
                Some("\"1\""),
                r#"{"request_id":"r"}"#
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone()
            .oneshot(action(
                "/v1/vms/vm-1/actions/start",
                Some("k"),
                Some("1"),
                r#"{"request_id":"r"}"#
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone()
            .oneshot(action(
                "/v1/vms/vm-1/actions/start",
                Some("k"),
                Some("\"1\""),
                "{"
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let valid = app
        .clone()
        .oneshot(action(
            "/v1/vms/vm-1/actions/start",
            Some("k"),
            Some("\"1\""),
            r#"{"request_id":"r"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let operations = app
        .clone()
        .oneshot(Request::get("/v1/operations").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(body_json(operations).await, serde_json::json!([]));
    join_app(app, owner).await;
}

#[tokio::test]
async fn native_create_journals_durable_request_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "meta-create")
        .body(Body::from(
            serde_json::to_vec(&vm_request("meta-request", 1)).unwrap(),
        ))
        .unwrap();
    let response = app.clone().oneshot(create).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let entry = app
        .clone()
        .oneshot(
            Request::get("/v1/operations/native:v1:meta-request")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = body_json(entry).await;
    assert_eq!(body["request_metadata"]["requested_by"], "core-native-v1");
    assert_eq!(
        body["request_metadata"]["external_operation_id"],
        "meta-request"
    );
    assert!(body["request_metadata"]["legacy_generation"].is_null());
    assert!(
        body["request_metadata"]["request_unix_ms"]
            .as_i64()
            .is_some_and(|millis| millis > 0),
        "request_unix_ms must be positive"
    );
    join_app(app, owner).await;
}

#[tokio::test]
async fn native_update_and_delete_journal_durable_request_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "meta-create")
        .body(Body::from(
            serde_json::to_vec(&vm_request("meta-create", 1)).unwrap(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let update = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "meta-update")
        .header("if-match", "\"1\"")
        .body(Body::from(
            serde_json::to_vec(&vm_request("meta-update", 2)).unwrap(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(update).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let delete = Request::delete("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "meta-delete")
        .header("if-match", "\"2\"")
        .body(Body::from(r#"{"request_id":"meta-delete"}"#.to_owned()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(delete).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    for request_id in ["meta-create", "meta-update", "meta-delete"] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/v1/operations/native:v1:{request_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = body_json(response).await;
        assert_eq!(body["request_metadata"]["requested_by"], "core-native-v1");
        assert_eq!(
            body["request_metadata"]["external_operation_id"],
            request_id
        );
        assert!(body["request_metadata"]["legacy_generation"].is_null());
        assert!(
            body["request_metadata"]["request_unix_ms"]
                .as_i64()
                .is_some_and(|millis| millis > 0),
            "request_unix_ms must be positive"
        );
    }
    join_app(app, owner).await;
}

#[tokio::test]
async fn malformed_inputs_and_internal_failures_are_structured_and_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    for request in [
        Request::post("/v1/vms")
            .header("content-type", "application/json")
            .body(Body::from("{"))
            .unwrap(),
        Request::get("/v1/events?after=nope")
            .body(Body::empty())
            .unwrap(),
        Request::get("/v1/vms/%20").body(Body::empty()).unwrap(),
    ] {
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(response).await["code"], "invalid_request");
    }
    let parse_error = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
    let response = ApiError::Service(OperationServiceError::Json(parse_error)).into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = body_json(response).await;
    assert_eq!(body["message"], "Core authority request failed");
    assert!(!body.to_string().contains("line 1"));
    join_app(app, owner).await;
}

#[tokio::test]
async fn stopped_shared_authority_is_structured_503() {
    let dir = tempfile::tempdir().unwrap();
    let (authority, owner) = AuthorityActor::spawn(service(&dir), 1).unwrap();
    let app = router(authority.clone());
    authority.shutdown().await.unwrap();

    let response = app
        .clone()
        .oneshot(Request::get("/v1/host").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({
            "code": "authority_unavailable",
            "message": "Core authority is unavailable"
        })
    );
    drop(app);
    owner.join().await.unwrap();
}

#[tokio::test]
async fn strict_preconditions_use_412_for_stale_versions() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "create")
        .body(Body::from(
            serde_json::to_vec(&vm_request("create", 1)).unwrap(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    for invalid in ["1", "W/\"1\"", "\"01\"", "\"0\"", "\"+1\"", "\"1\", \"2\""] {
        let request = Request::patch("/v1/vms/vm-1")
            .header("content-type", "application/json")
            .header("idempotency-key", format!("k-{invalid}"))
            .header("if-match", invalid)
            .body(Body::from(
                serde_json::to_vec(&vm_request("update", 2)).unwrap(),
            ))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    let stale = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "stale")
        .header("if-match", "\"2\"")
        .body(Body::from(
            serde_json::to_vec(&vm_request("stale", 3)).unwrap(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(stale).await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );
    join_app(app, owner).await;
}

#[tokio::test]
async fn native_update_vm_persists_compute_only_and_rejects_immutable_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app(&dir);
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "update-test-create")
        .body(Body::from(
            serde_json::to_vec(&vm_request("update-test-create", 1)).unwrap(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::ACCEPTED
    );

    // A compute-only PATCH journals UpdateVm and advances the desired
    // definition; no live-update capability is implied.
    let mut update = vm_request("update-compute", 2);
    update["definition"]["compute"]["vcpus"] = serde_json::json!(4);
    update["definition"]["compute"]["memory_bytes"] = serde_json::json!(2097152);
    let update = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "update-compute")
        .header("if-match", "\"1\"")
        .body(Body::from(serde_json::to_vec(&update).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(update).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = body_json(response).await;
    assert_eq!(body["disposition"], "accepted");
    assert_eq!(body["operation_id"], "native:v1:update-compute");
    assert_eq!(body["resource_version"], 2);

    let operation = app
        .clone()
        .oneshot(
            Request::get("/v1/operations/native:v1:update-compute")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(operation.status(), StatusCode::OK);
    let operation = body_json(operation).await;
    assert_eq!(operation["operation"]["kind"], "update_vm");
    assert_eq!(operation["request"]["command"]["command"], "update_vm");
    assert_eq!(operation["request"]["expected_vm_version"], 1);
    assert_eq!(
        operation["request"]["command"]["definition"]["compute"]["vcpus"],
        serde_json::json!(4)
    );
    assert_eq!(
        operation["request"]["command"]["definition"]["compute"]["memory_bytes"],
        serde_json::json!(2097152)
    );

    let current = app
        .clone()
        .oneshot(Request::get("/v1/vms/vm-1").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let current = body_json(current).await;
    assert_eq!(current["compute"]["vcpus"], serde_json::json!(4));
    assert_eq!(
        current["compute"]["memory_bytes"],
        serde_json::json!(2097152)
    );
    assert_eq!(current["resource_version"], 2);

    // Immutable definition fields are refused before journaling.
    let mut renamed = vm_request("update-rename", 3);
    renamed["definition"]["name"] = serde_json::json!("renamed");
    let mut boot_changed = vm_request("update-boot", 3);
    boot_changed["definition"]["boot"]["kernel"] = serde_json::json!("/other-kernel");
    let mut storage_changed = vm_request("update-storage", 3);
    storage_changed["definition"]["storage"] = serde_json::json!([{
        "attachment_id": "vol-1",
        "storage_ref": "vol-1",
    }]);
    let mut power_changed = vm_request("update-power", 3);
    power_changed["definition"]["requested_power_state"] = serde_json::json!("running");
    for (key, request_id, payload) in [
        ("update-rename", "update-rename", renamed),
        ("update-boot", "update-boot", boot_changed),
        ("update-storage", "update-storage", storage_changed),
        ("update-power", "update-power", power_changed),
    ] {
        let request = Request::patch("/v1/vms/vm-1")
            .header("content-type", "application/json")
            .header("idempotency-key", key)
            .header("if-match", "\"2\"")
            .body(Body::from(serde_json::to_vec(&payload).unwrap()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "{key}: immutable change must be invalid"
        );
        let body = body_json(response).await;
        assert_eq!(body["code"], "invalid_request", "{key}: {body}");
        let operation = app
            .clone()
            .oneshot(
                Request::get(format!("/v1/operations/native:v1:{request_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            operation.status(),
            StatusCode::NOT_FOUND,
            "{key}: rejected update must not journal"
        );
    }

    // A stale If-Match is a 412 precondition failure and journals nothing.
    let mut stale = vm_request("update-stale", 2);
    stale["definition"]["compute"]["vcpus"] = serde_json::json!(8);
    let stale = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "update-stale")
        .header("if-match", "\"1\"")
        .body(Body::from(serde_json::to_vec(&stale).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(stale).await.unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(body_json(response).await["code"], "precondition_failed");

    // Updating a VM the authority does not know is structured 404 and
    // journals nothing.
    let mut missing = vm_request("update-missing", 2);
    missing["definition"]["id"] = serde_json::json!("vm-missing");
    missing["definition"]["name"] = serde_json::json!("vm-missing");
    let missing = Request::patch("/v1/vms/vm-missing")
        .header("content-type", "application/json")
        .header("idempotency-key", "update-missing")
        .header("if-match", "\"1\"")
        .body(Body::from(serde_json::to_vec(&missing).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(missing).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(response).await["code"], "not_found");

    join_app(app, owner).await;
}

#[tokio::test]
async fn compute_reservation_create_fails_closed_without_internal_support() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app_with_support(&dir, false);
    let mut reserved = vm_request("reserved-fence", 1);
    reserved["definition"]["compute"]["max_vcpus"] = serde_json::json!(8);
    reserved["definition"]["compute"]["max_memory_bytes"] = serde_json::json!(4194304);
    reserved["definition"]["compute"]["memory_hotplug_method"] = serde_json::json!("acpi");
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "reserved-fence")
        .body(Body::from(serde_json::to_vec(&reserved).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(create).await.unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(body_json(response).await["code"], "precondition_failed");
    for uri in ["/v1/vms", "/v1/operations", "/v1/events?after=0&limit=100"] {
        let response = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            body_json(response).await,
            serde_json::json!([]),
            "{uri}: refusal must leave no VM/operation/event side effect"
        );
    }

    // Capabilities remain exact and advertise no compute-reservation token.
    let capabilities = app
        .clone()
        .oneshot(
            Request::get("/v1/host/capabilities")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let raw = String::from_utf8(
        capabilities
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!raw.to_ascii_lowercase().contains("reservation"));
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        value,
        serde_json::to_value(HostCapabilities::default()).unwrap()
    );
    assert_eq!(value["live_update_vcpus"], serde_json::json!(false));
    assert_eq!(value["live_update_memory"], serde_json::json!(false));
    join_app(app, owner).await;
}

#[tokio::test]
async fn compute_reservation_create_update_preserve_if_match_and_reject_immutable_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (app, owner) = app_with_support(&dir, true);
    let mut reserved = vm_request("reserved-create", 1);
    reserved["definition"]["compute"]["max_vcpus"] = serde_json::json!(8);
    reserved["definition"]["compute"]["max_memory_bytes"] = serde_json::json!(4194304);
    reserved["definition"]["compute"]["memory_hotplug_method"] = serde_json::json!("acpi");
    let create = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "reserved-create")
        .body(Body::from(serde_json::to_vec(&reserved).unwrap()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let stored = app
        .clone()
        .oneshot(Request::get("/v1/vms/vm-1").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let stored = body_json(stored).await;
    assert_eq!(stored["compute"]["max_vcpus"], serde_json::json!(8));
    assert_eq!(
        stored["compute"]["max_memory_bytes"],
        serde_json::json!(4194304)
    );
    assert_eq!(
        stored["compute"]["memory_hotplug_method"],
        serde_json::json!("acpi")
    );

    let mut within = vm_request("reserved-within", 2);
    within["definition"]["compute"]["vcpus"] = serde_json::json!(2);
    within["definition"]["compute"]["memory_bytes"] = serde_json::json!(2097152);
    within["definition"]["compute"]["max_vcpus"] = serde_json::json!(8);
    within["definition"]["compute"]["max_memory_bytes"] = serde_json::json!(4194304);
    within["definition"]["compute"]["memory_hotplug_method"] = serde_json::json!("acpi");

    let update = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "reserved-within")
        .header("if-match", "\"1\"")
        .body(Body::from(serde_json::to_vec(&within).unwrap()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(update).await.unwrap().status(),
        StatusCode::ACCEPTED
    );

    // Stale If-Match remains 412 and journals nothing.
    let stale = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "reserved-stale")
        .header("if-match", "\"1\"")
        .body(Body::from(serde_json::to_vec(&within).unwrap()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(stale).await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );
    let stale_op = app
        .clone()
        .oneshot(
            Request::get("/v1/operations/native:v1:reserved-stale")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_op.status(), StatusCode::NOT_FOUND);

    // Reservation changes are rejected before journaling as invalid request.
    let mut changed = within.clone();
    changed["request_id"] = serde_json::json!("reserved-change");
    changed["definition"]["resource_version"] = serde_json::json!(3);
    changed["definition"]["compute"]["max_vcpus"] = serde_json::json!(16);
    let change = Request::patch("/v1/vms/vm-1")
        .header("content-type", "application/json")
        .header("idempotency-key", "reserved-change")
        .header("if-match", "\"2\"")
        .body(Body::from(serde_json::to_vec(&changed).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(change).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["code"], "invalid_request");
    let missing = app
        .clone()
        .oneshot(
            Request::get("/v1/operations/native:v1:reserved-change")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // virtio-mem remains a typed unsupported/precondition refusal before
    // journaling.
    let mut virtio = vm_request("reserved-virtio", 1);
    virtio["definition"]["compute"]["max_memory_bytes"] = serde_json::json!(4194304);
    virtio["definition"]["compute"]["memory_hotplug_method"] = serde_json::json!("virtio-mem");
    let virtio = Request::post("/v1/vms")
        .header("content-type", "application/json")
        .header("idempotency-key", "reserved-virtio")
        .body(Body::from(serde_json::to_vec(&virtio).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(virtio).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["code"], "invalid_request");
    let response = app
        .clone()
        .oneshot(
            Request::get("/v1/operations/native:v1:reserved-virtio")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    join_app(app, owner).await;
}
