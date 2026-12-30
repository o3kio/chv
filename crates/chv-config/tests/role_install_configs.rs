#![allow(clippy::expect_used, reason = "integration test code")]

//! Contract test for the multi-host TOMLs emitted by `scripts/install.sh`.
//!
//! The shell renderer calls the exact functions the role installer uses, then
//! this test loads both files through `chv_config` and asserts the multi-host
//! gates pass. Keep the renderer in sync when the installer's config shape
//! changes; the test is deliberately a black-box read of the emitted files.

use std::path::{Path, PathBuf};
use std::process::Command;

use chv_config::{
    load_agent_config, load_controlplane_config, AgentTransportMode, DeploymentTopology,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root")
}

fn render(out: &Path) {
    let script = repo_root().join("tests/scripts/role-install-config-contract.sh");
    let output = Command::new("bash")
        .arg(&script)
        .arg(out)
        .output()
        .expect("run role config renderer");
    assert!(
        output.status.success(),
        "renderer failed: status={:?} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn generated_control_plane_config_passes_the_multi_host_gates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    render(tmp.path());

    let cfg = load_controlplane_config(Some(&tmp.path().join("controlplane.toml")))
        .expect("generated control-plane config must load and validate");

    assert_eq!(cfg.deployment.topology, DeploymentTopology::MultiHost);
    assert!(!cfg.grpc_bind.ip().is_loopback());
    assert_eq!(cfg.agent_transport.mode, AgentTransportMode::Tcp);
    assert!(
        cfg.agent_transport.tls.is_some(),
        "multi-host dispatch requires [agent_transport.tls]"
    );
    let tls = cfg.tls;
    assert!(tls.server_cert_path.is_some());
    assert!(tls.server_key_path.is_some());
    assert!(tls.client_ca_path.is_some());
    assert!(tls.ca_cert_path.is_some());
    assert!(tls.ca_key_path.is_some());
    let migration = cfg.migration;
    assert!(
        migration
            .ca_cert_path
            .as_deref()
            .is_some_and(|p| p.ends_with("migration-ca.crt")),
        "role install must configure the ADR-056 migration CA cert: {:?}",
        migration.ca_cert_path
    );
    assert!(
        migration
            .ca_key_path
            .as_deref()
            .is_some_and(|p| p.ends_with("migration-ca.key")),
        "role install must configure the ADR-056 migration CA key on the control plane: {:?}",
        migration.ca_key_path
    );
    let enrollment = cfg.node_enrollment;
    assert_eq!(
        enrollment.public_url.as_deref(),
        Some("https://192.0.2.12:8443"),
        "role install must configure the node-enrollment gRPC endpoint"
    );
    assert_eq!(
        enrollment.installer_base_url.as_deref(),
        Some("https://192.0.2.12"),
        "role install must configure the edge URL that serves /install-node.sh"
    );
    assert!(
        enrollment
            .cp_server_ca_cert_path
            .as_deref()
            .is_some_and(|p| p.ends_with("cp-server-ca.crt")),
        "node enrollment must expose the CP server CA path: {:?}",
        enrollment.cp_server_ca_cert_path
    );
    assert!(
        enrollment
            .cp_client_ca_cert_path
            .as_deref()
            .is_some_and(|p| p.ends_with("cp-client-ca.crt")),
        "node enrollment must expose the CP client CA path: {:?}",
        enrollment.cp_client_ca_cert_path
    );
}

#[test]
fn generated_agent_config_passes_the_multi_host_gates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    render(tmp.path());

    let cfg = load_agent_config(Some(&tmp.path().join("agent.toml")))
        .expect("generated agent config must load and validate");

    assert_eq!(cfg.deployment.topology, DeploymentTopology::MultiHost);
    assert_eq!(cfg.node_id, "node-a");
    assert!(
        cfg.control_plane_ca_cert_path.is_some(),
        "multi-host requires a dedicated control-plane server CA"
    );
    let grpc = cfg.agent.grpc.as_ref().expect("[agent.grpc] is required");
    assert_eq!(grpc.port, 9443);
    assert_eq!(grpc.advertise_addr.to_string(), "192.0.2.11");
    assert!(
        grpc.client_ca_path
            .to_string_lossy()
            .contains("cp-client-ca.crt"),
        "the node listener must trust the control-plane client CA: {:?}",
        grpc.client_ca_path
    );
    assert_eq!(grpc.allowed_client_identity, "chv-controlplane-client");
    assert!(
        cfg.effective_console_jwt_secret().len() >= 32,
        "the shared secret must satisfy the agent's minimum length"
    );
}

#[test]
fn generated_join_agent_configs_disable_console_and_never_write_jwt_secret() {
    let tmp = tempfile::tempdir().expect("tempdir");
    render(tmp.path());

    for name in ["agent-join-bundle.toml", "agent-join-token.toml"] {
        let path = tmp.path().join(name);
        let text = std::fs::read_to_string(&path).expect("read join agent config");
        assert!(
            !text.contains("jwt_secret"),
            "{name} must not contain jwt_secret"
        );
        let cfg = load_agent_config(Some(&path))
            .unwrap_or_else(|error| panic!("{name} must load: {error}"));
        assert_eq!(cfg.deployment.topology, DeploymentTopology::MultiHost);
        assert!(
            !cfg.console_enabled,
            "{name} must explicitly disable the console"
        );
        assert_eq!(cfg.node_id, "node-a");
        assert!(cfg
            .control_plane_ca_cert_path
            .as_deref()
            .is_some_and(|p| p.ends_with("cp-server-ca.crt")));
        let grpc = cfg.agent.grpc.as_ref().expect("[agent.grpc] is required");
        assert_eq!(grpc.port, 9443);
        assert_eq!(grpc.advertise_addr.to_string(), "192.0.2.11");
    }

    let bundle = load_agent_config(Some(&tmp.path().join("agent-join-bundle.toml")))
        .expect("load bundle join config");
    assert!(
        bundle.bootstrap_token_path.is_some(),
        "bundle join must point at the installed one-time bootstrap token"
    );
    assert!(bundle.tls_cert_path.is_some() && bundle.tls_key_path.is_some());

    let token = load_agent_config(Some(&tmp.path().join("agent-join-token.toml")))
        .expect("load token join config");
    assert!(
        token.bootstrap_token_path.is_none(),
        "token join is already enrolled and must not carry bootstrap paths"
    );
    assert!(token.tls_cert_path.is_none() && token.tls_key_path.is_none());
}

#[test]
fn the_multi_host_gate_still_refuses_an_agent_without_a_control_plane_ca() {
    let tmp = tempfile::tempdir().expect("tempdir");
    render(tmp.path());

    let path = tmp.path().join("agent.toml");
    let text = std::fs::read_to_string(&path).expect("read agent config");
    let without = text
        .lines()
        .filter(|line| !line.starts_with("control_plane_ca_cert_path"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, without).expect("rewrite agent config");

    let err = load_agent_config(Some(&path))
        .expect_err("a multi-host agent without control_plane_ca_cert_path must be refused");
    assert!(
        err.to_string().contains("control_plane_ca_cert_path"),
        "expected the topology gate's error, got: {err}"
    );
}
