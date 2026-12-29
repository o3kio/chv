//! Bare package installs ship neither node CA material nor edge TLS material.
//! Startup validation must report the mandatory node CA read failure before
//! attempting to read the optional `[http_tls]` listener certificate, matching
//! the fail-closed contract asserted by `scripts/integration/qual/clean-install.sh`.

use std::process::Command;

#[test]
fn missing_node_ca_is_reported_before_optional_http_tls_certificate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("certs");
    let runtime = dir.path().join("runtime");
    let agent_runtime = dir.path().join("agent-runtime");
    let db_path = dir.path().join("controlplane.db");
    let config = format!(
        r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
metrics_bind = "127.0.0.1:0"
log_level = "info"
runtime_dir = "{runtime}"
agent_runtime_dir = "{agent_runtime}"
jwt_secret = "startup-ca-validation-test-secret-0123456789"

[security]
production = false
allow_insecure_agent_auth = true

[database]
url = "sqlite://{db}"
migrations_dir = "{migrations}"

[monitoring]
enabled = false

[tls]
ca_cert_path = "{missing}/ca.crt"
ca_key_path = "{missing}/ca.key"
server_cert_path = "{missing}/server.crt"
server_key_path = "{missing}/server.key"
client_ca_path = "{missing}/ca.crt"

[http_tls]
server_cert_path = "{missing}/edge.crt"
server_key_path = "{missing}/edge.key"
"#,
        runtime = runtime.display(),
        agent_runtime = agent_runtime.display(),
        db = db_path.display(),
        migrations = concat!(env!("CARGO_MANIFEST_DIR"), "/migrations"),
        missing = missing.display(),
    );
    let config_path = dir.path().join("controlplane.toml");
    std::fs::write(&config_path, config).expect("write config");

    let output = Command::new(env!("CARGO_BIN_EXE_chv-controlplane"))
        .arg(&config_path)
        .output()
        .expect("run chv-controlplane");

    assert!(
        !output.status.success(),
        "control plane must fail closed on missing TLS material; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to read CA certificate"),
        "stderr must name the mandatory CA read failure; got: {stderr}"
    );
    assert!(
        !stderr.contains("failed to read http_tls server certificate"),
        "optional edge certificate read must not mask the node CA failure; got: {stderr}"
    );
}
