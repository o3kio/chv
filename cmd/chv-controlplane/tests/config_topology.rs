//! cluster-1.0 E00: `deployment.topology` is validated once at boot, not when
//! the first cluster request arrives.
//!
//! A `multi-host` declaration with a loopback control-plane gRPC bind is
//! `TOPOLOGY_MISMATCH` (ADR-029 §7). This drives the real binary so the check
//! is proven to survive argument parsing, config loading, and the error return
//! path — not just the loader's unit test.

use std::process::Command;

/// A config that passes every other loader check; only the topology pairing is
/// wrong, so the failure is attributable to the E00 validation.
const MULTI_HOST_LOOPBACK: &str = r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "legacy-master-0123456789abcdef0123456789abcdef"

[security]
production = false
allow_insecure_agent_auth = true

[deployment]
topology = "multi-host"
"#;

#[test]
fn control_plane_exits_non_zero_on_multi_host_with_loopback_grpc_bind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("controlplane.toml");
    std::fs::write(&config_path, MULTI_HOST_LOOPBACK).expect("write config");

    let output = Command::new(env!("CARGO_BIN_EXE_chv-controlplane"))
        .arg(&config_path)
        .output()
        .expect("run chv-controlplane");

    assert!(
        !output.status.success(),
        "control plane must refuse the topology; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("TopologyMismatch"),
        "stderr must carry the typed refusal; got: {stderr}"
    );
    assert!(
        stderr.contains("multi-host"),
        "stderr must name the conflicting declaration; got: {stderr}"
    );
}
