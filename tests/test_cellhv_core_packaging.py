import hashlib
import http.client
import http.server
import os
import pathlib
import re
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[1]


def _run_stubbed_install_nginx(installer, nginx_dir, *, plaintext):
    root = nginx_dir.parent
    bin_dir = root / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    log = root / "calls.log"
    for name in ("nginx", "systemctl"):
        tool = bin_dir / name
        tool.write_text(
            "#!/bin/bash\n" f"printf '{name} %s\\n' \"$*\" >> '{log}'\n"
        )
        tool.chmod(0o755)
    env = dict(os.environ)
    env.update(
        PATH=f"{bin_dir}:{env.get('PATH', os.defpath)}",
        CHV_NGINX_DIR=str(nginx_dir),
        INSTALL_CHV_PLAINTEXT_HTTP="1" if plaintext else "0",
        CHV_TEST_INSTALLER=str(installer),
    )
    script = (
        'source "$CHV_TEST_INSTALLER"\n'
        "ensure_edge_cert() { :; }\n"
        "configure_webui_env() { :; }\n"
        "install_nginx\n"
    )
    result = subprocess.run(
        ["bash", "-c", script],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    return result, log


def _start_mock_backend(name, records):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            records.append(
                {
                    "path": self.path,
                    "headers": {
                        key.lower(): value for key, value in self.headers.items()
                    },
                }
            )
            body = name.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server


def _free_loopback_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class CellHvCorePackagingTests(unittest.TestCase):
    def test_shipped_agent_defaults_are_explicit_and_disabled_by_wiring(self):
        for relative in ("docs/examples/agent.toml", "packaging/config/chv.yaml"):
            text = (ROOT / relative).read_text()
            self.assertIn("core_store_path", text)
            self.assertIn("/var/lib/chv/agent/core.db", text)
            self.assertIn("core_api_socket_path", text)
            self.assertIn("/run/chv/core/core-v1.sock", text)
        policy = (ROOT / "config/cellhv-core-identity-policy-v1.json").read_text()
        self.assertIn('"production_startup_enforced": false', policy)

    def test_agent_unit_has_private_systemd_parents_and_unprivileged_identity(self):
        unit = (ROOT / "packaging/systemd/chv-agent.service").read_text()
        self.assertIn("User=chv", unit)
        self.assertIn("Group=chv", unit)
        self.assertIn("UMask=002", unit)
        self.assertIn("RuntimeDirectory=chv/agent", unit)
        self.assertIn("RuntimeDirectoryMode=0775", unit)
        self.assertIn("StateDirectoryMode=0700", unit)
        self.assertIn("ExecStartPre=+/usr/bin/install -d -m 0700", unit)
        self.assertNotIn("ExecStartPost=", unit)
        self.assertIn("ExecStopPost=-/bin/rm -f /run/chv/agent/api.sock", unit)
        self.assertNotRegex(unit, r"rm\s+-f\s+/run/chv/core/core-v1\.sock")

    def test_agent_unit_creates_sidecar_runtime_dirs_on_every_boot(self):
        # The agent supervises chv-stord/chv-nwd as the unprivileged `chv`
        # user. `/run/chv` is recreated root-owned on every boot, so without
        # explicit install -d the sidecars fail with EACCES and the node stays
        # Failed after a reboot.
        #
        # `/run/netns` is nwd's mount-namespace anchor and needs the same
        # existence guarantee, but it must keep the ownership the shipped
        # tmpfiles entry pins (`root:chv 0770`): the install.sh qual leg asserts
        # `CHECK /run/netns 770 root:chv` after the units are up, and creating
        # it as `chv:chv 0775` from this root ExecStartPre hands the service
        # user ownership of a root-owned anchor on every boot.
        netns_line = (
            "ExecStartPre=+/usr/bin/install -d -m 0770 -o root -g chv /run/netns"
        )
        sidecar_line = (
            "ExecStartPre=+/usr/bin/install -d -m 0775 -o chv -g chv "
            "/run/chv/stord /run/chv/nwd"
        )
        tmpfiles = (ROOT / "packaging/tmpfiles/chv-node.conf").read_text()
        self.assertIn("d /run/netns 0770 root chv -", tmpfiles)
        for relative in (
            "packaging/systemd/chv-agent.service",
            "docs/examples/systemd/chv-agent.service",
        ):
            unit = (ROOT / relative).read_text()
            self.assertIn(sidecar_line, unit)
            self.assertIn(netns_line, unit)
            netns_managers = [
                line
                for line in unit.splitlines()
                if line.startswith("ExecStartPre=") and "/run/netns" in line
            ]
            self.assertEqual(
                netns_managers,
                [netns_line],
                f"{relative} must manage /run/netns from exactly one root-owned "
                "line that matches the tmpfiles ownership",
            )
            self.assertNotIn(
                "/run/chv/stord /run/chv/nwd /run/netns",
                unit,
                f"{relative} must not create /run/netns as chv-owned",
            )

    def test_agent_unit_restart_preserves_vms_and_sibling_runtime_dirs(self):
        # Field-qualification blocker: `KillMode=mixed` SIGKILLs the whole
        # cgroup when the main process exits (killing every running VMM),
        # and `RuntimeDirectory=chv` made systemd remove /run/chv
        # recursively, unlinking the separately-managed chv-stord/chv-nwd
        # sockets. VMs must outlive the agent and the supervisor must be
        # able to adopt the living daemons after a restart.
        unit = (ROOT / "packaging/systemd/chv-agent.service").read_text()
        self.assertIn("KillMode=process", unit)
        self.assertNotIn("KillMode=mixed", unit)
        self.assertIn("RuntimeDirectory=chv/agent", unit)
        self.assertNotRegex(unit, r"(?m)^RuntimeDirectory=chv$")
        self.assertIn("TimeoutStopSec=75", unit)

    def test_standalone_and_packaged_agent_units_have_security_parity(self):
        # PR #334 ("install.sh ships canonical units") removed the embedded
        # unit heredoc this test originally parsed. install.sh now installs
        # the canonical unit files verbatim: from the release tarball's
        # systemd/ (populated from docs/examples/systemd/ by
        # scripts/build-release.sh) or, from a repository checkout,
        # packaging/systemd/ itself. Standalone-vs-packaged parity is
        # therefore between the .deb unit (packaging/systemd/) and the
        # standalone-install unit source (docs/examples/systemd/).
        packaged = (ROOT / "packaging/systemd/chv-agent.service").read_text()
        standalone = (ROOT / "docs/examples/systemd/chv-agent.service").read_text()
        installer = (ROOT / "scripts/install.sh").read_text()
        # Parity is structural: install.sh must keep installing the
        # canonical units instead of embedding its own copy — the embedded
        # pre-#334 unit shadowed the packaged units in /etc/systemd/system
        # and drifted away from their hardening.
        self.assertNotIn("cat > /etc/systemd/system/chv-agent.service", installer)
        self.assertIn("packaging/systemd/chv-agent.service", installer)
        for directive in (
            "User=chv",
            "Group=chv",
            "UMask=002",
            "KillMode=process",
            "RuntimeDirectory=chv/agent",
            "RuntimeDirectoryMode=0775",
            "StateDirectory=chv/agent",
            "StateDirectoryMode=0700",
            "DeviceAllow=/dev/kvm rw",
            "DeviceAllow=/dev/net/tun rw",
        ):
            self.assertIn(directive, packaged)
            self.assertIn(directive, standalone)
        self.assertIn("ExecStartPre=+/usr/bin/install -d -m 0700", standalone)
        self.assertNotIn("ExecStartPost=", standalone)

    def test_controlplane_units_are_inert_without_their_config(self):
        # #1066: the packaged control-plane unit must be inert when its config
        # is absent (role-installed agent-only hosts that have the unit but no
        # /etc/chv/controlplane.toml). A failed ConditionPathExists skips the
        # unit as inactive (not failed) and does not apply Restart=, so
        # start/restart is a clean no-op instead of the lab's ~29 739-restart
        # crash loop on the missing config.
        directive = "ConditionPathExists=/etc/chv/controlplane.toml"
        packaged = (ROOT / "packaging/systemd/chv-controlplane.service").read_text()
        standalone = (ROOT / "docs/examples/systemd/chv-controlplane.service").read_text()
        for relative, unit in (
            ("packaging/systemd/chv-controlplane.service", packaged),
            ("docs/examples/systemd/chv-controlplane.service", standalone),
        ):
            unit_section = unit.split("[Unit]", 1)[1].split("\n[", 1)[0]
            self.assertIn(directive, unit_section, relative)
        self.assertEqual(
            packaged,
            standalone,
            "the packaged and example control-plane units must stay aligned",
        )

    def test_controlplane_units_support_default_tls_edge_and_optional_webui_env(self):
        # D7: the binary-served TLS default binds :443 as the unprivileged
        # chv user (minimal CAP_NET_BIND_SERVICE), and install.sh/
        # quick-install.sh pin CHV_COOKIE_SECURE=1 in the optional
        # /etc/chv/webui.env rather than overloading the pointer-only
        # encryption.env shim.
        for relative in (
            "packaging/systemd/chv-controlplane.service",
            "docs/examples/systemd/chv-controlplane.service",
        ):
            unit = (ROOT / relative).read_text()
            self.assertIn("EnvironmentFile=-/etc/chv/encryption.env", unit)
            self.assertIn("EnvironmentFile=-/etc/chv/webui.env", unit)
            self.assertIn("AmbientCapabilities=CAP_NET_BIND_SERVICE", unit)
            self.assertIn("CapabilityBoundingSet=CAP_NET_BIND_SERVICE", unit)
            self.assertNotIn("CHV_COOKIE_SECURE", unit.split("[Service]", 1)[1].split("ExecStart=", 1)[0])

    def test_installers_default_to_tls_with_explicit_plaintext_opt_out(self):
        installer = (ROOT / "scripts/install.sh").read_text()
        for needle in (
            'INSTALL_CHV_PLAINTEXT_HTTP="${INSTALL_CHV_PLAINTEXT_HTTP:-0}"',
            'INSTALL_CHV_TLS_CERT="${INSTALL_CHV_TLS_CERT:-}"',
            'INSTALL_CHV_TLS_KEY="${INSTALL_CHV_TLS_KEY:-}"',
            'edge_tls_enabled() {',
            'validate_supplied_edge_tls() {',
            'ensure_edge_cert() {',
            'configure_webui_env() {',
            'listen 443 ssl;',
            'ssl_protocols TLSv1.2 TLSv1.3;',
            'add_header Strict-Transport-Security "max-age=31536000" always;',
            'return 301 https://$host$request_uri;',
            'location ^~ /internal/ {',
            'map $http_upgrade $connection_upgrade',
            'chv-console-backends.conf',
            'DEPRECATED',
            'location ~ ^/ws/vms/[^/]+/[^/]+/console$ {',
            'proxy_pass http://127.0.0.1:8080;',
            'proxy_set_header Upgrade $http_upgrade;',
            'proxy_set_header Connection $connection_upgrade;',
            'proxy_set_header X-Forwarded-Proto $scheme;',
            'proxy_read_timeout 3600s;',
            'proxy_send_timeout 3600s;',
            'console_bind = "127.0.0.1:8444"',
            'CHV_COOKIE_SECURE=1',
            'rm -f "$env_file"',
        ):
            self.assertIn(needle, installer)
        self.assertNotIn("proxy_pass http://127.0.0.1:8444", installer)
        self.assertNotIn("rewrite ^/ws/vms/", installer)
        self.assertNotIn("proxy_pass http://$ws_backend;", installer)

        quick = (ROOT / "scripts/quick-install.sh").read_text()
        for needle in (
            'INSTALL_CHV_PLAINTEXT_HTTP="${INSTALL_CHV_PLAINTEXT_HTTP:-0}"',
            'INSTALL_CHV_TLS_CERT="${INSTALL_CHV_TLS_CERT:-}"',
            'INSTALL_CHV_TLS_KEY="${INSTALL_CHV_TLS_KEY:-}"',
            'quick_edge_tls_enabled() {',
            'validate_supplied_edge_tls() {',
            'ensure_edge_cert() {',
            'configure_webui_env() {',
            'http_bind="0.0.0.0:443"',
            '[http_tls]',
            'server_cert_path = "${CHV_CONFIG_DIR}/certs/edge.crt"',
            'server_key_path = "${CHV_CONFIG_DIR}/certs/edge.key"',
            'http_bind="0.0.0.0:8080"',
            'CHV_COOKIE_SECURE=1',
            'args+=(--cacert "$ca")',
            'https://127.0.0.1:',
        ):
            self.assertIn(needle, quick)
        self.assertNotRegex(quick, r"curl[^\n]*(?:\s-k\b|--insecure)")
        # Never force Secure cookies when the effective config is plaintext.
        self.assertIn('if quick_edge_tls_enabled; then\n        if ! { [ -f "$env_file" ]', quick)
        self.assertIn('else\n        rm -f "$env_file"', quick)

    def test_packaged_webui_examples_default_to_tls_edge(self):
        for relative in (
            "packaging/nginx/chv-example.conf",
            "docs/examples/nginx/chv-ui.conf",
        ):
            conf = (ROOT / relative).read_text()
            active_conf = "\n".join(
                line for line in conf.splitlines() if not line.lstrip().startswith("#")
            )
            for needle in (
                "listen 443 ssl;",
                "ssl_certificate /etc/chv/certs/edge.crt;",
                "ssl_certificate_key /etc/chv/certs/edge.key;",
                "ssl_protocols TLSv1.2 TLSv1.3;",
                'add_header Strict-Transport-Security "max-age=31536000" always;',
                "return 301 https://$host$request_uri;",
                "location ^~ /internal/ {",
                "proxy_set_header X-Forwarded-Proto $scheme;",
                "proxy_pass http://127.0.0.1:8080;",
            ):
                self.assertIn(needle, active_conf, relative)
            for forbidden in (
                "root /opt/chv/ui;",
                "root /usr/share/chv/ui;",
                "try_files ",
                "proxy_hide_header Content-Security-Policy",
                "add_header Content-Security-Policy",
            ):
                self.assertNotIn(forbidden, active_conf, relative)
        for relative in (
            "packaging/nginx/chv-example.conf",
            "docs/examples/nginx/chv-ui.conf",
        ):
            conf = (ROOT / relative).read_text()
            conf_flat = " ".join(
                line.lstrip("# ").strip() for line in conf.splitlines()
            )
            active_maps = [
                line
                for line in conf.splitlines()
                if re.match(r"\s*map\s+\$request_uri\s+\$ws_backend\s*\{", line)
            ]
            self.assertEqual(len(active_maps), 0, relative)
            self.assertIn(
                "location ~ ^/ws/vms/[^/]+/[^/]+/console$ {", conf, relative
            )
            self.assertIn("proxy_pass http://127.0.0.1:8080;", conf, relative)
            self.assertNotIn("proxy_pass http://127.0.0.1:8444", conf, relative)
            self.assertNotIn("rewrite ^/ws/vms/", conf, relative)
            self.assertNotIn("proxy_pass http://$ws_backend;", conf, relative)
            for needle in (
                "new node port",
                "mTLS gRPC",
                ":9443",
                "Unix socket",
                "127.0.0.1:8444",
                "Never expose",
                "Sec-WebSocket-Protocol",
                "boot-log",
                "Legacy direct mode",
                "CODE-SUPPORTED, UNQUALIFIED",
                "ADR-029",
            ):
                self.assertIn(needle, conf_flat, relative)

        example = (ROOT / "packaging/nginx/chv-example.conf").read_text()
        self.assertIn("map $http_upgrade $connection_upgrade", example)
        docs_readme = (ROOT / "docs/examples/nginx/README.md").read_text()
        for needle in (
            "does **not** require nginx",
            "proxy-only",
            "Content-Security-Policy",
            "new node port",
            "mTLS gRPC",
            "Unix socket",
            "127.0.0.1:8444",
            "Sec-WebSocket-Protocol",
            "boot-log",
            "Legacy / Direct Mode",
            "CODE-SUPPORTED, UNQUALIFIED",
            "ADR-029",
        ):
            self.assertIn(needle, docs_readme)
        self.assertIn("location ~ ^/ws/vms/[^/]+/[^/]+/console$", example)

        controlplane_example = (ROOT / "docs/examples/controlplane.toml").read_text()
        grpc_tls = controlplane_example.split("\n[tls]\n", 1)[1].split("\n[", 1)[0]
        self.assertIn('client_ca_path = "/etc/chv/certs/ca.crt"', grpc_tls)
        http_tls = controlplane_example.split("\n[http_tls]\n", 1)[1].split("\n[", 1)[0]
        self.assertIn("server_cert_path", http_tls)
        self.assertIn("server_key_path", http_tls)
        self.assertNotIn("client_ca_path", http_tls)

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_install_nginx_routes_console_through_bff_and_preserves_legacy_map(self):
        installer = ROOT / "scripts/install.sh"
        for plaintext in (False, True):
            with tempfile.TemporaryDirectory() as td:
                tmp = pathlib.Path(td)
                nginx_dir = tmp / "nginx"
                result, log = _run_stubbed_install_nginx(
                    installer, nginx_dir, plaintext=plaintext
                )
                self.assertEqual(result.returncode, 0, result.stderr)

                site_path = nginx_dir / "sites-available" / "chv"
                site = site_path.read_text()
                enabled = nginx_dir / "sites-enabled" / "chv"
                self.assertTrue(enabled.is_symlink())
                self.assertEqual(enabled.resolve(), site_path.resolve())
                self.assertIn("location ^~ /internal/ {", site)
                self.assertIn(
                    "location ~ ^/ws/vms/[^/]+/[^/]+/console$ {", site
                )
                self.assertIn("proxy_pass http://127.0.0.1:8080;", site)
                self.assertNotIn("proxy_pass http://127.0.0.1:8444", site)
                self.assertNotIn("rewrite ^/ws/vms/", site)
                self.assertNotIn("proxy_pass http://$ws_backend;", site)
                for header in (
                    "proxy_set_header Upgrade $http_upgrade;",
                    "proxy_set_header Connection $connection_upgrade;",
                    "proxy_set_header Host $host;",
                    "proxy_set_header X-Forwarded-Proto $scheme;",
                    "proxy_read_timeout 3600s;",
                    "proxy_send_timeout 3600s;",
                ):
                    self.assertIn(header, site)

                backends_path = nginx_dir / "conf.d" / "chv-console-backends.conf"
                backends = backends_path.read_text()
                self.assertIn("LEGACY", backends)
                self.assertIn("DEPRECATED", backends)
                self.assertIn("not required", backends)
                active_maps = [
                    line
                    for line in backends.splitlines()
                    if re.match(
                        r"\s*map\s+\$request_uri\s+\$ws_backend\s*\{", line
                    )
                ]
                self.assertEqual(len(active_maps), 1)
                self.assertRegex(
                    backends, r"(?m)^\s*default\s+127\.0\.0\.1:8444;\s*$"
                )
                self.assertEqual(backends_path.stat().st_mode & 0o777, 0o644)
                self.assertEqual(
                    (nginx_dir / "conf.d" / "chv-websocket-map.conf").stat().st_mode
                    & 0o777,
                    0o644,
                )
                for directory in ("conf.d", "sites-available", "sites-enabled"):
                    self.assertEqual(
                        (nginx_dir / directory).stat().st_mode & 0o777,
                        0o755,
                        directory,
                    )
                if os.geteuid() == 0:
                    self.assertEqual(backends_path.stat().st_uid, 0)
                    self.assertEqual(backends_path.stat().st_gid, 0)
                if plaintext:
                    self.assertNotIn("listen 443 ssl;", site)
                    self.assertIn("listen 80;", site)
                else:
                    self.assertIn("listen 443 ssl;", site)
                    self.assertIn("ssl_certificate /etc/chv/certs/edge.crt;", site)
                    self.assertIn(
                        "ssl_certificate_key /etc/chv/certs/edge.key;", site
                    )
                calls = log.read_text()
                self.assertIn("nginx -t", calls)
                self.assertIn("systemctl restart nginx", calls)

                # Operator mappings in the legacy create-once drop-in must
                # survive a rerun while the managed site is refreshed and still
                # targets the BFF, never the map.
                mapping_line = "    ~^/ws/vms/node-x/ 127.0.0.1:18444;"
                custom_map = backends.replace(
                    "    # ~^/ws/vms/node-1/ 192.168.1.10:8444;",
                    mapping_line,
                )
                self.assertIn(mapping_line, custom_map)
                backends_path.write_text(custom_map)
                result, _ = _run_stubbed_install_nginx(
                    installer, nginx_dir, plaintext=plaintext
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(backends_path.read_text(), custom_map)
                self.assertIn(mapping_line, backends_path.read_text())
                refreshed = site_path.read_text()
                self.assertIn(
                    "proxy_pass http://127.0.0.1:8080;", refreshed
                )
                self.assertNotIn("proxy_pass http://$ws_backend;", refreshed)

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_live_nginx_routes_console_unchanged_to_bff(self):
        nginx_bin = shutil.which("nginx")
        if not nginx_bin and os.access("/usr/sbin/nginx", os.X_OK):
            nginx_bin = "/usr/sbin/nginx"
        if not nginx_bin:
            self.skipTest(
                "nginx binary is unavailable; install nginx to run the live "
                "console-routing contract test"
            )

        installer = ROOT / "scripts/install.sh"
        bff_records = []
        bff_server = _start_mock_backend("bff", bff_records)
        bff_port = bff_server.server_address[1]
        proc = None
        try:
            with tempfile.TemporaryDirectory() as td:
                root = pathlib.Path(td)
                nginx_dir = root / "nginx"
                result, _ = _run_stubbed_install_nginx(
                    installer, nginx_dir, plaintext=True
                )
                self.assertEqual(result.returncode, 0, result.stderr)

                # Keep the legacy drop-in present and valid; the managed site
                # must not route through it.
                backends_path = (
                    nginx_dir / "conf.d" / "chv-console-backends.conf"
                )
                self.assertIn("DEPRECATED", backends_path.read_text())

                edge_port = _free_loopback_port()
                site_path = nginx_dir / "sites-available" / "chv"
                site = site_path.read_text()
                self.assertEqual(site.count("listen 80;"), 1)
                site = site.replace(
                    "listen 80;", f"listen 127.0.0.1:{edge_port};", 1
                )
                self.assertIn("proxy_pass http://127.0.0.1:8080;", site)
                site = site.replace(
                    "proxy_pass http://127.0.0.1:8080;",
                    f"proxy_pass http://127.0.0.1:{bff_port};",
                )
                site_path.write_text(site)

                prefix = root / "nginx-prefix"
                for temp_name in (
                    "client_body",
                    "proxy",
                    "fastcgi",
                    "uwsgi",
                    "scgi",
                ):
                    (prefix / "tmp" / temp_name).mkdir(parents=True)
                error_log = prefix / "error.log"
                nginx_conf = prefix / "nginx.conf"
                nginx_conf.write_text(
                    f"daemon off;\n"
                    f"master_process off;\n"
                    f"pid {prefix}/nginx.pid;\n"
                    f"error_log {error_log} info;\n"
                    "events { worker_connections 64; }\n"
                    "http {\n"
                    "    access_log off;\n"
                    f"    client_body_temp_path {prefix}/tmp/client_body;\n"
                    f"    proxy_temp_path {prefix}/tmp/proxy;\n"
                    f"    fastcgi_temp_path {prefix}/tmp/fastcgi;\n"
                    f"    uwsgi_temp_path {prefix}/tmp/uwsgi;\n"
                    f"    scgi_temp_path {prefix}/tmp/scgi;\n"
                    f"    include {nginx_dir}/conf.d/*.conf;\n"
                    f"    include {nginx_dir}/sites-enabled/*;\n"
                    "}\n"
                )
                proc = subprocess.Popen(
                    [
                        nginx_bin,
                        "-p",
                        f"{prefix}/",
                        "-c",
                        str(nginx_conf),
                    ],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    if proc.poll() is not None:
                        out, err = proc.communicate(timeout=1)
                        log = (
                            error_log.read_text(errors="replace")
                            if error_log.exists()
                            else ""
                        )
                        self.fail(
                            "nginx exited before serving: "
                            f"rc={proc.returncode} stderr={err or out} log={log}"
                        )
                    try:
                        with socket.create_connection(
                            ("127.0.0.1", edge_port), timeout=0.2
                        ):
                            break
                    except OSError:
                        time.sleep(0.05)
                else:
                    self.fail(f"nginx did not listen on 127.0.0.1:{edge_port}")

                def get(path, headers=None):
                    conn = http.client.HTTPConnection(
                        "127.0.0.1", edge_port, timeout=5
                    )
                    try:
                        conn.request(
                            "GET",
                            path,
                            headers={"Host": "chv.test", **(headers or {})},
                        )
                        response = conn.getresponse()
                        return response.status, response.read().decode()
                    finally:
                        conn.close()

                status, body = get(
                    "/ws/vms/node-x/vm-1/console?a=b",
                    {
                        "Upgrade": "websocket",
                        "Connection": "Upgrade",
                        "Sec-WebSocket-Protocol": "ticket-abc",
                    },
                )
                self.assertEqual((status, body), (200, "bff"))
                self.assertEqual(len(bff_records), 1)
                # The full same-origin path (including node id and query) is
                # forwarded unchanged to the BFF; never rewritten to /vms/...
                self.assertEqual(
                    bff_records[0]["path"],
                    "/ws/vms/node-x/vm-1/console?a=b",
                )
                self.assertEqual(
                    bff_records[0]["headers"].get(
                        "sec-websocket-protocol"
                    ),
                    "ticket-abc",
                )
                self.assertEqual(
                    bff_records[0]["headers"].get("upgrade", "").lower(),
                    "websocket",
                )

                status, body = get("/ws/vms/unmapped-node/vm-2/console?x=1")
                self.assertEqual((status, body), (200, "bff"))
                self.assertEqual(
                    bff_records[1]["path"],
                    "/ws/vms/unmapped-node/vm-2/console?x=1",
                )
                self.assertEqual(len(bff_records), 2)

                status, _body = get("/internal/bootstrap-token")
                self.assertEqual(status, 404)
                self.assertEqual(len(bff_records), 2)
        finally:
            if proc is not None:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                for stream in (proc.stdout, proc.stderr):
                    if stream is not None:
                        stream.close()
            bff_server.shutdown()
            bff_server.server_close()

    def test_webui_smoke_exercises_tls_edge_contract(self):
        smoke = (ROOT / "scripts/package/smoke-webui.sh").read_text()
        self.assertIn('EDGE_URL="https://127.0.0.1"', smoke)
        self.assertIn("--cacert /etc/chv/certs/ca.crt", smoke)
        self.assertIn("http://127.0.0.1:80/", smoke)  # redirect-only check
        self.assertIn("strict-transport-security", smoke)
        self.assertIn("chv_session=.*; Secure", smoke)
        self.assertIn("WEBUI_SMOKE_TLS_PORT", smoke)
        self.assertIn("CSP_SCRIPT_SRC", smoke)
        self.assertIn("unsafe-inline", smoke)
        self.assertIn("webui-browser-smoke.mjs", smoke)
        self.assertIn("WEBUI_SMOKE_URL=", smoke)
        browser_smoke = (
            ROOT / "scripts/package/webui-browser-smoke.mjs"
        ).read_text()
        self.assertIn("securitypolicyviolation", browser_smoke)
        self.assertIn("authenticate session", browser_smoke)
        self.assertIn("/ws/vms/", browser_smoke)
        self.assertIn("new WebSocket(", browser_smoke)
        self.assertIn("isConnectSrcViolation", browser_smoke)
        self.assertIn("console WebSocket connect-src CSP violations:", browser_smoke)
        self.assertIn("unexpectedly opened with an invalid ticket", browser_smoke)
        self.assertIn("wss:", browser_smoke)
        # wsProbe is read after the outer try/finally; it must be declared at
        # top level (block-scoped declarations inside try are not visible).
        outer_try = browser_smoke.index("\ntry {\n")
        ws_probe_decl = browser_smoke.find("let wsProbe = null;")
        self.assertNotEqual(ws_probe_decl, -1)
        self.assertLess(ws_probe_decl, outer_try)
        self.assertEqual(browser_smoke.count("let wsProbe = null;"), 1)
        workflow = (ROOT / ".github/workflows/package-pr.yml").read_text()
        self.assertIn("playwright install --with-deps chromium", workflow)
        entrypoint = (ROOT / "packaging/container/webui-smoke-entrypoint.sh").read_text()
        self.assertIn("edge.crt", entrypoint)
        self.assertIn("CHV_COOKIE_SECURE=1", entrypoint)
        dockerfile = (ROOT / "packaging/container/Dockerfile.webui-smoke").read_text()
        self.assertIn("EXPOSE 80 443", dockerfile)

    def test_webui_browser_smoke_executes_without_block_scope_error(self):
        node = shutil.which("node")
        if not node:
            self.skipTest("node is not installed")
        source = (ROOT / "scripts/package/webui-browser-smoke.mjs").read_text()
        playwright_stub = r"""
global.window = {};
const docListeners = {};
global.document = {
  addEventListener(type, fn) {
    (docListeners[type] ||= []).push(fn);
  },
  removeEventListener(type, fn) {
    docListeners[type] = (docListeners[type] || []).filter((item) => item !== fn);
  }
};
global.location = { protocol: 'https:', host: '127.0.0.1:18443' };
class FakeWebSocket {
  static CLOSED = 3;
  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
    this.readyState = 0;
    this.listeners = {};
    setTimeout(() => {
      this.readyState = 3;
      for (const fn of this.listeners.error || []) fn({});
      for (const fn of this.listeners.close || []) fn({ code: 1006 });
    }, 0);
  }
  addEventListener(type, fn) {
    (this.listeners[type] ||= []).push(fn);
  }
  close() {
    this.readyState = 3;
  }
}
global.WebSocket = FakeWebSocket;
const page = {
  addInitScript(fn) {
    fn();
  },
  on() {},
  async goto() {
    return { status: () => 200 };
  },
  getByRole() {
    return { waitFor: async () => {} };
  },
  locator() {
    return { waitFor: async () => {} };
  },
  async evaluate(fn, arg) {
    return fn(arg);
  }
};
const browser = {
  async newContext() {
    return { async newPage() { return page; } };
  },
  async close() {}
};
module.exports = {
  chromium: { async launch() { return browser; } }
};
"""
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            script = root / "scripts/package/webui-browser-smoke.mjs"
            script.parent.mkdir(parents=True)
            script.write_text(source)
            ui = root / "ui"
            package = ui / "node_modules/@playwright/test"
            package.mkdir(parents=True)
            (ui / "package.json").write_text('{"name":"ui","private":true}\n')
            (package / "package.json").write_text(
                '{"name":"@playwright/test","version":"0.0.0","main":"index.cjs"}\n'
            )
            (package / "index.cjs").write_text(playwright_stub)
            result = subprocess.run(
                [node, str(script)],
                cwd=root,
                env={**os.environ, "WEBUI_SMOKE_WS_TIMEOUT_MS": "500"},
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            self.assertEqual(
                result.returncode,
                0,
                msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
            )
            self.assertIn("PASS:", result.stdout)
            self.assertIn("same-origin console WSS probe settled", result.stdout)

    def test_credential_bearing_curl_calls_avoid_process_argv(self):
        scripts = [
            "scripts/install.sh",
            "scripts/quick-install.sh",
            "scripts/integration/qual/fresh-host.sh",
            "scripts/integration/qual/install-sh-leg.sh",
            "scripts/package/smoke-webui.sh",
        ]
        texts = {relative: (ROOT / relative).read_text() for relative in scripts}
        forbidden = [
            r'''--data-binary\s+['"]\{[^}]*"(?:password|token|current_password|new_password)"''',
            r'''(?:^|\s)-d\s+['"]\{[^}]*"(?:password|token|current_password|new_password)"''',
            r'''-H\s+['"]Authorization:\s*Bearer''',
            r'''-H\s+['"]\$auth_header['"]''',
        ]
        for relative, text in texts.items():
            for pattern in forbidden:
                self.assertIsNone(
                    re.search(pattern, text),
                    f"{relative} still passes credentials in curl argv ({pattern})",
                )

        fresh = texts["scripts/integration/qual/fresh-host.sh"]
        self.assertIn("make_auth_header_file() {", fresh)
        self.assertIn("--data-binary @-", fresh)
        self.assertIn('-H "@${auth_file}"', fresh)
        self.assertIn("-H @-", fresh)

        install_sh_leg = texts["scripts/integration/qual/install-sh-leg.sh"]
        self.assertIn("--data-binary @-", install_sh_leg)

        installer = texts["scripts/install.sh"]
        self.assertIn("--data-binary @-", installer)
        self.assertIn("-H @-", installer)

        quick = texts["scripts/quick-install.sh"]
        self.assertIn("--data-binary @-", quick)

        smoke = texts["scripts/package/smoke-webui.sh"]
        self.assertIn("edge_request_secret() {", smoke)
        self.assertIn('--env-file "${ADMIN_ENV}"', smoke)
        self.assertIn('--data-binary "@$body_file"', smoke)
        self.assertIn('-H "@$hdr_file"', smoke)
        self.assertIn("do_secret_request", smoke)
        self.assertNotRegex(smoke, r'-e\s+"?CHV_SMOKE_ADMIN_PASSWORD')
        self.assertNotIn("CHV_SMOKE_ADMIN_PASSWORD=${ADMIN_PASSWORD}", smoke)

        # Password hashing helpers must read seeds from stdin, never argv.
        for relative, expected in (
            ("scripts/install.sh", "htpasswd -niBC 12 admin"),
            ("scripts/quick-install.sh", "htpasswd -niBC 12 admin"),
            ("packaging/container/webui-smoke-entrypoint.sh", "htpasswd -niBC 12 admin"),
        ):
            text = (ROOT / relative).read_text()
            self.assertIn(expected, text, relative)
            self.assertNotIn('sys.argv[1].encode', text, relative)
            self.assertNotRegex(
                text,
                r"htpasswd\s+-[A-Za-z]*b[A-Za-z]*\s+[^\n]*\$(?:\{?plaintext_pw|\{?ADMIN_PASSWORD)",
                relative,
            )

    def test_quick_install_edge_signing_uses_temp_ca_serial(self):
        # Signing must not write a serial sidecar next to /etc/chv/certs/ca.key.
        quick = (ROOT / "scripts/quick-install.sh").read_text()
        self.assertIn('-CAserial "${ext_dir}/edge.srl" -CAcreateserial', quick)
        self.assertNotIn('-CAcreateserial -out "${ext_dir}/edge.crt"', quick)
        self.assertNotIn("${cert_dir}/ca.srl", quick)
        installer = (ROOT / "scripts/install.sh").read_text()
        self.assertIn('-CAserial "${ext_dir}/edge.srl" -CAcreateserial', installer)

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_completion_banner_heredocs_render_under_set_u(self):
        installer = (ROOT / "scripts/install.sh").read_text()

        # Every unquoted heredoc in install.sh must escape literal nginx
        # variables; otherwise set -u aborts after a successful install.
        lines = installer.splitlines()
        i = 0
        while i < len(lines):
            match = re.search(
                r"<<-?\s*(['\"]?)([A-Za-z_][A-Za-z0-9_]*)\1", lines[i]
            )
            if not match:
                i += 1
                continue
            quoted = bool(match.group(1))
            delimiter = match.group(2)
            i += 1
            while i < len(lines) and lines[i].strip() != delimiter:
                if not quoted:
                    bad = re.search(
                        r"(?<!\\)\$\{?(?:request_uri|ws_backend)\}?\b",
                        lines[i],
                    )
                    self.assertIsNone(
                        bad,
                        f"unescaped nginx variable in unquoted heredoc "
                        f"line {i + 1}: {lines[i].strip()}",
                    )
                i += 1
            i += 1

        def extract_banner(marker):
            marker_pos = installer.index(marker)
            start = installer.rfind("cat <<EOF", 0, marker_pos)
            self.assertNotEqual(start, -1)
            end = installer.index("\nEOF\n", marker_pos) + len("\nEOF")
            return installer[start:end]

        prelude = """set -eu
edge_tls_enabled() { return 0; }
INSTALL_CHV_VERSION=0.0.0-test
INSTALL_CHV_GRPC_BIND=0.0.0.0:9103
INSTALL_CHV_TLS_CERT=
cp_address=192.0.2.10
cp_port=9103
CHV_CONFIG_DIR=/etc/chv
CHV_NGINX_DIR=/etc/nginx
CHV_DB_PATH=/var/lib/chv/controlplane.db
CHV_NODE_ID=node-1
LOCAL_IP=192.0.2.10
SCRIPT_DIR=/opt/chv
role_scripts_dir=/opt/chv/scripts
"""
        for marker, expected_literals in (
            ("CHV Multi-Host Control Plane Ready", ("127.0.0.1:8080", "127.0.0.1:8444")),
            (
                "CHV All-in-One Installation Complete!",
                ("127.0.0.1:8080", "127.0.0.1:8444"),
            ),
        ):
            heredoc = extract_banner(marker)
            result = subprocess.run(
                ["bash", "-eu"],
                input=prelude + heredoc + "\n",
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                result.returncode,
                0,
                f"{marker} banner failed under bash -eu: {result.stderr}",
            )
            self.assertIn("Console:", result.stdout)
            for literal in expected_literals:
                self.assertIn(literal, result.stdout)

    def test_console_ticket_key_provisioning_is_manual_and_documented(self):
        # #1348: default installers/packages must not generate or configure
        # console/boot-log signing keys; operators provision a CP-only Ed25519
        # keypair manually. Legacy direct mode is explicit default-off opt-in.
        for relative in (
            "scripts/install.sh",
            "scripts/quick-install.sh",
            "scripts/package/smoke-webui.sh",
        ):
            script = (ROOT / relative).read_text()
            self.assertNotIn("genpkey -algorithm Ed25519", script, relative)
            self.assertNotIn("console-ticket-signing.pem", script, relative)
        quick = (ROOT / "scripts/quick-install.sh").read_text()
        for needle in (
            "does NOT generate or configure those keys",
            "console_ticket_signing_key_path",
            "console_ticket_verify_key_path",
            "console_legacy_direct_enabled = true",
            "never expose :8444",
        ):
            self.assertIn(needle, quick)

        operations = (ROOT / "docs/OPERATIONS.md").read_text()
        for needle in (
            "does **not** generate or configure console/boot-log signing",
            "openssl genpkey -algorithm Ed25519",
            "openssl pkey -in /etc/chv/console-ticket-signing.pem -pubout",
            "root:chv",
            "0640",
            "console_legacy_direct_enabled = true",
            "Rotation and rollback",
            "Troubleshooting",
        ):
            self.assertIn(needle, operations)
        deployment = (ROOT / "docs/DEPLOYMENT.md").read_text()
        for needle in (
            "does **not** generate or configure console/boot-log signing keys",
            "openssl genpkey -algorithm Ed25519",
            "console_ticket_signing_key_path",
            "console_ticket_verify_key_path",
            "console_legacy_direct_enabled = true",
            "CONSOLE_ROUTE_UNAVAILABLE",
        ):
            self.assertIn(needle, deployment)
        controlplane_example = (ROOT / "docs/examples/controlplane.toml").read_text()
        self.assertIn("console_ticket_signing_key_path", controlplane_example)
        self.assertIn("console_legacy_direct_enabled = false", controlplane_example)

        def assert_top_level_opt_in(label, snippet):
            opt_in = snippet.index("console_legacy_direct_enabled")
            first_table = re.search(r"^\[", snippet, re.MULTILINE)
            self.assertIsNotNone(first_table, f"{label}: expected table header")
            self.assertLess(
                opt_in,
                first_table.start(),
                f"{label}: console_legacy_direct_enabled must be top-level "
                "before the first TOML table header, not under [secrets]",
            )

        assert_top_level_opt_in("docs/examples/controlplane.toml", controlplane_example)

        deployment_block = deployment.split(
            "**`/etc/chv/controlplane.toml`**", 1
        )[1].split("```toml", 1)[1].split("```", 1)[0]
        assert_top_level_opt_in("docs/DEPLOYMENT.md config block", deployment_block)

        operations_block = operations.split(
            "Control plane `/etc/chv/controlplane.toml`:", 1
        )[1].split("```toml", 1)[1].split("```", 1)[0]
        assert_top_level_opt_in("docs/OPERATIONS.md config block", operations_block)
        agent_example = (ROOT / "docs/examples/agent.toml").read_text()
        self.assertIn("console_ticket_verify_key_path", agent_example)
        self.assertNotIn("console_ticket_signing_key_path =", agent_example)
        changelog = (ROOT / "CHANGELOG.md").read_text().split(
            "## [Unreleased]", 1
        )[1].split("\n## ", 1)[0]
        for needle in (
            "console/boot-log",
            "#1348",
            "[CODE-SUPPORTED, UNQUALIFIED]",
            "console_ticket_signing_key_path",
            "console_ticket_verify_key_path",
            "console_legacy_direct_enabled = true",
            "no new node port",
            "must never be exposed",
        ):
            self.assertIn(needle, changelog)

    def test_role_control_plane_trust_ca_banner_and_docs_align(self):
        installer = (ROOT / "scripts/install.sh").read_text()
        banner = installer.split("CHV Multi-Host Control Plane Ready", 1)[1].split(
            "EOF", 1
        )[0]
        self.assertIn("${CHV_CONFIG_DIR}/pki/cp-server-ca.crt", banner)
        self.assertIn("signs edge.crt", banner)
        self.assertIn("node --control-plane-ca-cert", banner)
        for needle in (
            "chv-console-backends.conf",
            "/ws/vms/... -> BFF 127.0.0.1:8080",
            "mTLS gRPC :9443",
            "no new node port",
            "127.0.0.1:8444",
            "loopback-only",
            "never expose :8444",
            "deprecated and not required",
            "control-plane/management network",
            "ADR-029",
            "[CODE-SUPPORTED, UNQUALIFIED]",
            "#1348",
            "never copy to join-mode nodes",
            "online join flow",
            "chvctl node join-token create",
            "Legacy manual bootstrap flow",
        ):
            self.assertIn(needle, banner)

        all_in_one = installer.split(
            "CHV All-in-One Installation Complete", 1
        )[1].split("EOF", 1)[0]
        for needle in (
            "chv-console-backends.conf",
            "127.0.0.1:8444",
            "127.0.0.1:8080",
            "Unix socket",
            "no new node port",
            "loopback-only",
            "never expose :8444",
            "deprecated and not required",
            "control-plane/management network",
            "ADR-029",
            "#1348",
        ):
            self.assertIn(needle, all_in_one)

        header = installer.split('set -euo pipefail', 1)[0]
        self.assertIn("CHV_NGINX_DIR", header)

        deployment = (ROOT / "docs/DEPLOYMENT.md").read_text()
        role_section = deployment.split("## Multi-Host Role Install", 1)[1].split(
            "\n## ", 1
        )[0]
        self.assertIn("/etc/chv/pki/cp-server-ca.crt", role_section)
        self.assertIn("/etc/chv/certs/edge.crt", role_section)
        self.assertIn("not** by the single-host all-in-one CA", role_section)
        self.assertIn("/etc/nginx/conf.d/chv-console-backends.conf", role_section)
        self.assertIn("legacy", role_section.lower())
        self.assertIn("no new node port", role_section.lower())
        self.assertIn("127.0.0.1:8080", role_section)
        self.assertIn("127.0.0.1:8444", role_section)
        self.assertIn(":9443", role_section)
        self.assertIn("ADR-029", role_section)
        self.assertIn("#1348", role_section)

        multi = deployment.split("## Multi-Node WebSocket Console Routing", 1)[1]
        multi = multi.split("\n## ", 1)[0]
        multi_flat = " ".join(multi.split())
        for needle in (
            "no new node port",
            "mTLS gRPC",
            "`:9443`",
            "Unix socket",
            "BFF",
            '`console_bind = "127.0.0.1:8444"`',
            "never open `8444`",
            "`Sec-WebSocket-Protocol`",
            "`require_vm_owner`",
            "`POST /v1/vms/console`",
            "owning node",
            "legacy",
            "/etc/nginx/conf.d/chv-console-backends.conf",
            "preserved",
            "ADR-029",
            "#1348",
            "IP:port",
            "no nginx `resolver`",
            "502 `no resolver defined`",
            "PCRE regexes matched against the raw `$request_uri`",
            "percent-encoded variants",
            "[CODE-SUPPORTED, UNQUALIFIED]",
        ):
            self.assertIn(needle, multi_flat)

        reference = (ROOT / "docs/install/installer-reference.md").read_text()
        reference_flat = " ".join(reference.split())
        self.assertIn("/etc/nginx/conf.d/chv-console-backends.conf", reference)
        self.assertIn("preserve operator mappings", reference_flat)
        self.assertIn("| `CHV_NGINX_DIR` | `/etc/nginx` |", reference)
        self.assertIn("IP:port", reference_flat)
        self.assertIn("no nginx resolver", reference_flat)
        self.assertIn("PCRE regexes over raw `$request_uri`", reference_flat)
        self.assertIn(
            "`scripts/gen-node-bootstrap-cert.sh`-minted node ids", reference_flat
        )
        self.assertIn(
            "control-plane `NodeId`/enrollment path does not enforce",
            reference_flat,
        )
        self.assertIn("escape every PCRE metacharacter", reference_flat)
        self.assertIn("ADR-029", reference)
        self.assertIn("#1348", reference)

        uninstall = (ROOT / "docs/install/uninstall.md").read_text()
        uninstall_flat = " ".join(uninstall.split())
        self.assertIn("/etc/nginx/conf.d/chv-console-backends.conf", uninstall)
        self.assertIn("operator per-node console mappings", uninstall_flat)
        self.assertIn("install.sh --wipe", uninstall_flat)
        self.assertIn("quick-install.sh --uninstall", uninstall_flat)

        drop_in = installer.split(
            "cat > \"$console_backends_conf\" <<'EOF'", 1
        )[1].split("EOF", 1)[0]
        for needle in (
            "LEGACY",
            "DEPRECATED",
            "not referenced by the",
            "no per-node IP:8444 entries are required",
            "Map values MUST be IP:port literals",
            "no nginx resolver",
            '502 "no resolver defined"',
            "Map keys are PCRE regexes",
            "raw $request_uri",
            "^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$",
            "Node ids accepted by the installers",
            "scripts/gen-node-bootstrap-cert.sh",
            "control-plane NodeId/enrollment path does not enforce",
            "escape every PCRE metacharacter in the map key",
            "percent-encoded variants",
        ):
            self.assertIn(needle, drop_in)

        troubleshooting = (ROOT / "docs/install/troubleshooting.md").read_text()
        self.assertIn("multi-host `--role=control-plane`", troubleshooting)
        self.assertIn("/etc/chv/pki/cp-server-ca.crt", troubleshooting)
        self.assertIn(
            "instead, not `/etc/chv/certs/ca.crt`",
            " ".join(troubleshooting.split()),
        )

        pki_runbook = (ROOT / "docs/runbooks/multi-host-pki.md").read_text()
        self.assertIn("/etc/chv/certs/edge.crt", pki_runbook)
        self.assertIn("/etc/chv/pki/cp-server-ca.crt", pki_runbook)

    def test_agent_unit_orders_controlplane_without_pulling_it_in(self):
        # #1066 follow-up: ordering is the whole contract; the agent must not
        # pull the control plane in. chv-controlplane ships
        # /etc/chv/controlplane.toml as config|noreplace, so on a host with
        # every package installed the condition is TRUE and a Wants= pull-in
        # still starts a control plane the node should not run. Single-host
        # installs are unaffected because the installer enables and starts
        # chv-controlplane itself.
        for relative in (
            "packaging/systemd/chv-agent.service",
            "docs/examples/systemd/chv-agent.service",
        ):
            unit = (ROOT / relative).read_text()
            self.assertIn(
                "After=network.target chv-controlplane.service "
                "chv-stord.service chv-nwd.service",
                unit,
                relative,
            )
            wants_lines = [
                line for line in unit.splitlines() if line.startswith("Wants=")
            ]
            self.assertEqual(len(wants_lines), 1, f"{relative}: {wants_lines}")
            wanted = set(wants_lines[0].removeprefix("Wants=").split())
            self.assertEqual(
                wanted,
                {"chv-stord.service", "chv-nwd.service"},
                f"{relative} must not pull in the control plane",
            )

    def test_agent_unit_allows_the_vm_nic_device(self):
        # Field blocker B1: any DeviceAllow switches the unit to a closed
        # device cgroup, and cloud-hypervisor runs as a child of this unit.
        # /dev/net/tun is world-writable but the device cgroup still returns
        # EPERM on open() unless the device is allow-listed, so every
        # virtio-net attach failed and the VM booted without a NIC.
        for relative in (
            "packaging/systemd/chv-agent.service",
            "docs/examples/systemd/chv-agent.service",
        ):
            unit = (ROOT / relative).read_text()
            self.assertIn("DeviceAllow=/dev/kvm rw", unit)
            self.assertIn("DeviceAllow=/dev/net/tun rw", unit)

    def test_nwd_unit_can_bind_the_dhcp_server_port(self):
        # Field blocker B8: dnsmasq runs as a child of the non-root chv-nwd
        # unit and binds UDP/67. With the default
        # net.ipv4.ip_unprivileged_port_start=1024 and only NET_ADMIN/NET_RAW/
        # SYS_ADMIN, every spawn failed with "failed to bind DHCP server
        # socket: Permission denied". The exact cap set is pinned: losing
        # NET_BIND_SERVICE silently kills the documented DHCP path again.
        expected = "CAP_NET_ADMIN CAP_NET_RAW CAP_SYS_ADMIN CAP_NET_BIND_SERVICE"
        for relative in (
            "packaging/systemd/chv-nwd.service",
            "docs/examples/systemd/chv-nwd.service",
        ):
            unit = (ROOT / relative).read_text()
            self.assertIn(f"AmbientCapabilities={expected}", unit)
            self.assertIn(f"CapabilityBoundingSet={expected}", unit)

    def test_nwd_units_prepare_the_journal_directories(self):
        # Field blocker B9: nwd journals applied bridge-only topologies under
        # /var/lib/chv/nwd/topologies (and the last requested policy under
        # /var/lib/chv/nwd/policies) and replays both before serving. Service
        # exposures are journaled under /var/lib/chv/nwd/exposures so they
        # survive a restart (see ExposureStore). The unit must create those
        # directories before ExecStart (StateDirectory only creates
        # /var/lib/chv), with the daemon's identity so the non-root process can
        # write them under ProtectSystem=strict. Both unit copies are pinned
        # because the release tarball ships docs/examples/systemd/ while repo
        # checkouts and packages use packaging/systemd/; drift would leave the
        # directory to be created lazily by the store (as the service user)
        # instead of pre-created 0700 chv:chv by the unit.
        for relative in (
            "packaging/systemd/chv-nwd.service",
            "docs/examples/systemd/chv-nwd.service",
        ):
            unit = (ROOT / relative).read_text()
            self.assertIn(
                "ExecStartPre=+/usr/bin/install -d -m 0700 -o chv -g chv "
                "/var/lib/chv/nwd/topologies /var/lib/chv/nwd/policies "
                "/var/lib/chv/nwd/exposures /var/lib/chv/nwd/dhcp",
                unit,
            )

    def test_nwd_daemon_wires_the_durable_topology_journal(self):
        main = (ROOT / "cmd/chv-nwd/src/main.rs").read_text()
        self.assertIn(".with_topology_store(", main)
        self.assertIn(".with_policy_store(", main)
        self.assertIn(".with_exposure_store(", main)
        self.assertIn("TopologyStore::default_dir()", main)
        self.assertIn("PolicyStore::default_dir()", main)
        self.assertIn("ExposureStore::default_dir()", main)
        server = (ROOT / "crates/chv-nwd-core/src/server.rs").read_text()
        self.assertIn("recover_topologies().await", server)
        self.assertIn("recover_exposures().await", server)
        handlers = (ROOT / "crates/chv-nwd-core/src/handlers.rs").read_text()
        # Recovery must restore the guard set, not just the topology row.
        self.assertIn("recover_policies(&spec.network_id, &state)", handlers)
        self.assertIn(".set_firewall_policy(network_id, &version, &json", handlers)

    def test_nwd_durable_network_state_is_removed_by_wipe_and_package_removal(self):
        # rc.8 B9: nwd now replays a durable bridge-only topology journal at
        # startup. A --wipe reinstall (and package removal) tears the networks
        # down, so it must also drop the journal, or the fresh install would
        # resurrect the previous run's bridges from it.
        expected = 'rm -rf "${CHV_DATA_DIR:-/var/lib/chv}/nwd"'
        installer = (ROOT / "scripts/install.sh").read_text()
        cleanup = re.search(
            r"delete_chv_network_state\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        self.assertIn(expected, cleanup)

        # Package removal is deliberately surgical: the persistent root is
        # preserved, so the journal contents are deleted with find/rmdir
        # instead of a blanket `rm -rf` (which check-safety.sh rejects).
        preremove = (ROOT / "packaging/scripts/preremove.sh").read_text()
        cleanup = re.search(
            r"delete_chv_network_state\(\) \{(.*?)\n\}", preremove, re.S
        ).group(1)
        self.assertIn('nwd_state="${CHV_DATA_DIR:-/var/lib/chv}/nwd"', cleanup)
        self.assertIn('find "$nwd_state" -mindepth 1 -delete', cleanup)
        self.assertNotIn("rm -rf", cleanup)

    def test_install_surfaces_provision_exact_private_parents(self):
        postinstall = (ROOT / "packaging/scripts/postinstall.sh").read_text()
        tmpfiles = (ROOT / "packaging/tmpfiles/chv-node.conf").read_text()
        for path in ("/var/lib/chv/agent", "/run/chv/core"):
            self.assertIn(path, postinstall)
            self.assertRegex(tmpfiles, rf"d {re.escape(path)} 0700 chv chv -")
        self.assertRegex(tmpfiles, r"d /run/chv/agent 0775 chv chv -")

    def test_core_socket_and_runtime_lease_are_only_removed_by_explicit_wipe(self):
        # A normal stop/restart must never unlink Core's socket or its runtime
        # authority lease: doing so under a live Core splits authority. The one
        # explicit destructive path is install.sh --wipe, which regenerates the
        # node identity and therefore must remove the identity-bound Core
        # state (field blocker B5).
        forbidden = ("/run/chv/core/core-v1.sock", ".cellhv-runtime-authority.lease")
        installer = (ROOT / "scripts/install.sh").read_text()

        helper = re.search(
            r"remove_agent_authority_state\(\) \{(.*?)\n\}", installer, re.S
        )
        self.assertIsNotNone(helper, "the --wipe authority helper is missing")
        helper_body = helper.group(1)
        outside_helper = installer.replace(helper_body, "")

        for path in (ROOT / "packaging").rglob("*"):
            if not path.is_file():
                continue
            text = path.read_text(errors="ignore")
            for token in forbidden:
                for line in text.splitlines():
                    if token in line and re.search(r"\b(?:rm|remove|unlink)\b", line):
                        self.fail(f"{path}: destructive Core path line: {line}")
        for token in forbidden:
            for line in outside_helper.splitlines():
                if token in line and re.search(r"\b(?:rm|remove|unlink)\b", line):
                    self.fail(
                        "scripts/install.sh: destructive Core path line outside "
                        f"the --wipe helper: {line}"
                    )

        wipe_body = re.search(r"wipe_deployment\(\) \{(.*?)\n\}", installer, re.S).group(1)
        self.assertIn("remove_agent_authority_state", wipe_body)
        # Every Core writer must be stopped before its database/lease vanish.
        self.assertLess(
            wipe_body.index("remove_running_chv_processes"),
            wipe_body.index("remove_agent_authority_state"),
        )
        # The identity is regenerated only because /etc/chv is removed.
        self.assertLess(
            wipe_body.index("remove_agent_authority_state"),
            wipe_body.index("${CHV_CONFIG_DIR}"),
        )
        for expected in (
            "core.db",
            ".core.db.cellhv-runtime-authority.lease",
            "node-cache-v1.archive",
            # E01 role lane: the cached managed enrollment identity is
            # identity-bound authority state and must not survive the wipe.
            'rm -rf "${agent_dir}/identity"',
        ):
            self.assertIn(expected, helper_body)
        # A full teardown also destroys workload state: leftover agent/vms
        # made the next start fail closed with ArchiveMismatch.
        self.assertIn('rm -rf "${CHV_DATA_DIR}/agent/vms"', wipe_body)

    def test_default_seed_owns_the_gateway_once(self):
        # Field blocker B3: the legacy chvbr0 and nwd's bridge both carried the
        # seeded gateway, so the host routed guest traffic to chvbr0. When the
        # default network is seeded, the installer must leave the address to
        # chv-nwd and still provide forwarding/NAT, then verify single
        # ownership.
        installer = (ROOT / "scripts/install.sh").read_text()
        setup = re.search(r"setup_network\(\) \{(.*?)\n\}", installer, re.S).group(1)
        self.assertIn("enable_guest_forwarding", setup)
        # The seeded-network branch removes the legacy bridge (and its
        # persisted config/NAT) and returns before the legacy bridge is made.
        self.assertIn(
            'remove_chv_bridge_and_nat "${INSTALL_CHV_BRIDGE_NAME}"', setup
        )
        self.assertLess(
            setup.index('INSTALL_CHV_NO_SEED:-0'), setup.index("ip link add name")
        )
        self.assertLess(
            setup.index('INSTALL_CHV_NO_SEED:-0'),
            setup.index('ip addr add "${INSTALL_CHV_BRIDGE_CIDR}"'),
        )
        forwarding = re.search(
            r"enable_guest_forwarding\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        self.assertIn("net.ipv4.ip_forward=1", forwarding)
        self.assertIn("MASQUERADE", forwarding)

        seed = re.search(r"seed_dev_resources\(\) \{(.*?)\n\}", installer, re.S).group(1)
        # rc.9 clean-install blocker: a BFF-created network is fleet-wide
        # (networks.node_id IS NULL) and is only materialized when a VM
        # attaches (the agent ensures the topology on spec dispatch) or when
        # the agent replays VM-attached topologies at startup. The single-owner
        # gate polled 60 s *before* the installer's own dev-vm-1 create, so a
        # fresh seeding install could never find an owner and aborted every
        # time. The VM create must come first, and the final gate after it.
        network_create = '"${api_base}/v1/networks/create"'
        vm_create = '"${api_base}/v1/vms/create"'
        self.assertLess(seed.index(network_create), seed.index(vm_create))
        self.assertLess(
            seed.index(vm_create),
            seed.rindex('assert_single_gateway_owner "${gateway_ip}"'),
        )
        self.assertIn('\\"network_id\\": \\"${net_id}\\"', seed)
        # The attach is asynchronous and the agent seeds the volume before it
        # ensures the NIC; the post-attach gate must outlast a slow copy.
        self.assertIn('assert_single_gateway_owner "${gateway_ip}" 300', seed)
        self.assertEqual(
            seed.count('assert_single_gateway_owner "${gateway_ip}"'), 1
        )
        # Seeding is part of the documented install. Every precondition that
        # used to warn-and-return now fails the install: a silent skip leaves a
        # host with an unserved (or missing) default network while reporting
        # success. The name fallback is gone too: it made /v1/vms/create build
        # an implicit node-scoped network on the legacy chvbr0 bridge.
        self.assertNotIn("skipping dev resource seeding", seed)
        self.assertNotIn('net_id="default"', seed)
        for message in (
            "Control plane API ${api_base} was not healthy",
            "Cannot read ${CHV_CONFIG_DIR}/initial_admin_password",
            "${CHV_CONFIG_DIR}/initial_admin_password is empty",
            "Failed to login as admin",
            "no session token was returned",
            "Failed to create the seeded default network",
            "Base image is missing at ${BASE_IMAGE_PATH}",
            "No node reached TenantReady within 60s",
            "Failed to create the test VM",
        ):
            self.assertIn(message, seed)
        owner = re.search(
            r"assert_single_gateway_owner\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        self.assertIn("index($4, gw) == 1", owner)
        self.assertIn('gw="${gateway_ip}/"', owner)
        self.assertIn("sort -u", owner)
        self.assertIn('wait_seconds="${2:-60}"', owner)
        self.assertIn("-eq 0", owner)
        self.assertIn("-ne 1", owner)
        self.assertIn("fatal", owner)

        # Exercise the match against real `ip -o -4 addr show` shape. `$4` is
        # `addr/prefix`, so an equality test against `10.200.0.1/` never
        # matches; the prefix guard must select only the exact gateway and
        # reject the look-alike 10.200.0.10.
        sample = (
            "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever\n"
            "2: chvbr0    inet 10.200.0.10/24 brd 10.200.0.255 scope global chvbr0\\       valid_lft forever\n"
            "3: br-eac31935dc4f    inet 10.200.0.1/24 brd 10.200.0.255 scope global br-eac31935dc4f\\       valid_lft forever\n"
        )
        result = subprocess.run(
            ["awk", "-v", "gw=10.200.0.1/", "index($4, gw) == 1 { print $2 }"],
            input=sample,
            text=True,
            capture_output=True,
            check=True,
        )
        self.assertEqual(result.stdout.split(), ["br-eac31935dc4f"])

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_local_release_directory_reports_the_artifact_version(self):
        # Field evidence B7: the rc.6 clean-install transcript printed
        # "Version: 0.3.0" while installing 0.4.0-rc.6, because local
        # release-directory mode used the offline fallback pin. The completion
        # banner and the install record must name the artifact's own tag.
        source = (ROOT / "scripts/install.sh").read_text()
        helper = re.search(
            r"version_from_release_dir\(\) \{(.*?)\n\}", source, re.S
        ).group(0)
        self.assertIn("chv-*-linux-amd64", helper)
        self.assertIn('INSTALL_CHV_VERSION="$local_dir_version"', source)
        with tempfile.TemporaryDirectory() as tmp:
            cases = {
                "chv-0.4.0-rc.7-linux-amd64": "0.4.0-rc.7",
                "chv-0.4.0-rc.6-linux-amd64": "0.4.0-rc.6",
                "chv-0.3.0-linux-amd64": "0.3.0",
                "chv-0.4.0-rc.7-linux-amd64.tar.gz": "0.4.0-rc.7",
                "not-a-release": "",
                "chv-0.4.0-linux-amd64.bak": "",
            }
            script = "set -euo pipefail\n" + helper + "\n"
            for name in cases:
                path = pathlib.Path(tmp) / name
                if name.endswith(".tar.gz"):
                    path.write_text("")
                else:
                    path.mkdir()
                script += (
                    f"printf '%s\\n' \"$(version_from_release_dir '{path}')\"\n"
                )
            out = subprocess.run(
                ["bash", "-c", script], check=True, capture_output=True, text=True
            ).stdout.splitlines()
        self.assertEqual(out, list(cases.values()))

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_renamed_local_release_directory_uses_the_shipped_binary_version(self):
        # E01 role lane: an operator who extracts with --strip-components (or
        # renames the directory) loses the `chv-<version>-linux-amd64` name.
        # The installer must not print the stale stable pin as the artifact
        # version; it asks the shipped binary instead.
        source = (ROOT / "scripts/install.sh").read_text()
        helper = re.search(
            r"version_from_release_binary\(\) \{(.*?)\n\}", source, re.S
        ).group(0)
        self.assertIn('version_from_release_binary "$INSTALL_CHV_TARBALL_PATH"', source)
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            # The release tarball puts the binary under bin/; a local build
            # tree may have it at the root. Both must be probed.
            good = root / "renamed"
            (good / "bin").mkdir(parents=True)
            binary = good / "bin" / "chv-controlplane"
            binary.write_text(
                "#!/bin/sh\n"
                "printf 'chv-controlplane 0.4.0-rc.18 (commit deadbeef, build 2026-12-12, channel stable)\\n'\n"
            )
            binary.chmod(0o755)
            flat = root / "flat"
            flat.mkdir()
            (flat / "chv-controlplane").write_text(
                "#!/bin/sh\nprintf 'chv-controlplane 0.4.0 (commit deadbeef, build 2026-12-12, channel stable)\\n'\n"
            )
            (flat / "chv-controlplane").chmod(0o755)
            garbage = root / "garbage"
            (garbage / "bin").mkdir(parents=True)
            (garbage / "bin" / "chv-controlplane").write_text(
                "#!/bin/sh\nprintf 'not a version\\n'\n"
            )
            (garbage / "bin" / "chv-controlplane").chmod(0o755)
            empty = root / "empty"
            empty.mkdir()
            script = "set -euo pipefail\n" + helper + "\n"
            for path in (good, flat, garbage, empty, root / "absent"):
                script += (
                    f"printf '%s\\n' \"$(version_from_release_binary '{path}')\"\n"
                )
            out = subprocess.run(
                ["bash", "-c", script], check=True, capture_output=True, text=True
            ).stdout.splitlines()
        self.assertEqual(out, ["0.4.0-rc.18", "0.4.0", "", "", ""])

    def test_all_in_one_install_path_installs_chvctl(self):
        # #1037: `install.sh --wipe` from an all-in-one tarball installed the
        # four daemons but never chvctl, so a fresh host had no CLI and an
        # upgrade kept the previous release's binary in /usr/bin. Parse the
        # function body (not the whole file) so the role-path install cannot
        # satisfy this assertion.
        source = (ROOT / "scripts/install.sh").read_text()
        match = re.search(
            r"^install_binaries_and_assets\(\) \{(.*?)^\}", source, re.S | re.M
        )
        self.assertIsNotNone(match, "install_binaries_and_assets() not found")
        body = match.group(1)
        self.assertRegex(
            body,
            re.escape('install -m 755 "${EXTRACT_DIR}/bin/chvctl" /usr/bin/'),
        )
        # Older tarballs without bin/chvctl must warn and keep any existing
        # binary rather than failing the install.
        self.assertRegex(
            body,
            re.escape('if [ -f "${EXTRACT_DIR}/bin/chvctl" ]'),
        )
        self.assertIn("was left untouched", body)

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_qual_binaries_version_uses_chvctl_version_subcommand(self):
        # #1037 review: chvctl's clap `--version` is the short form only
        # (`chvctl 0.4.0`); the commit/build line is printed by the `version`
        # subcommand. The four daemons keep their `--version` build line, so
        # the shared assertion helper must not be weakened for them.
        source = (ROOT / "scripts/integration/qual/fresh-host.sh").read_text()
        match = re.search(
            r"^check_binaries_version\(\) \{(.*?)^\}", source, re.S | re.M
        )
        self.assertIsNotNone(match, "check_binaries_version() not found")
        body = match.group(1)
        self.assertIn(
            "for b in chv-controlplane chv-agent chv-stord chv-nwd; do", body
        )
        self.assertIn('"/usr/bin/${b}" --version', body)
        self.assertIn('"/usr/bin/chvctl" version', body)
        self.assertEqual(body.count('"/usr/bin/chvctl"'), 1)
        self.assertIn(
            'assert_binary_build_line "$b" "$v" "$expect_version" "$short_sha"',
            body,
        )
        # Pin the candidate-SHA argument too: passing "" here would silently
        # disable the chvctl commit assertion while every other check stayed
        # green.
        self.assertIn(
            'assert_binary_build_line chvctl "$v" "$expect_version" "$short_sha"',
            body,
        )

        helper_match = re.search(
            r"^assert_binary_build_line\(\) \{(.*?)^\}", source, re.S | re.M
        )
        self.assertIsNotNone(helper_match, "assert_binary_build_line() not found")
        helper = helper_match.group(0)
        script = (
            "set -uo pipefail\n"
            'ok() { printf "OK %s\\n" "$*"; }\n'
            'bad() { printf "BAD %s\\n" "$*"; }\n'
            "record() { :; }\n"
            + helper
            + "\n"
            "assert_binary_build_line chvctl "
            "'chvctl 0.4.0 (commit abc1234, build 2026-12-14, channel stable)' "
            "0.4.0 abc1234\n"
            "assert_binary_build_line chvctl 'chvctl 0.4.0' 0.4.0 abc1234\n"
        )
        out = subprocess.run(
            ["bash", "-c", script],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.splitlines()
        self.assertIn("OK chvctl reports version 0.4.0", out)
        self.assertIn("OK chvctl reports candidate commit abc1234", out)
        self.assertIn(
            "BAD chvctl does not report candidate commit abc1234: chvctl 0.4.0",
            out,
        )

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_qual_unit_check_uses_literal_systemctl_cat(self):
        # #1078: FragmentPath alone is not enough evidence. The literal
        # `systemctl cat` view must contain the vendor unit and no legacy
        # /etc full-unit override; drop-ins are allowed.
        source = (ROOT / "scripts/integration/qual/fresh-host.sh").read_text()
        match = re.search(
            r"^check_unit_fragment_source\(\) \{(.*?)^}", source, re.S | re.M
        )
        self.assertIsNotNone(match, "check_unit_fragment_source() not found")
        function = match.group(0)
        clean = (
            "# /usr/lib/systemd/system/chv-agent.service\n"
            "[Unit]\n"
            "Description=CHV agent\n"
            "# /etc/systemd/system/chv-agent.service.d/override.conf\n"
            "[Service]\n"
            "Environment=EXAMPLE=1\n"
        )
        shadowed = (
            "# /usr/lib/systemd/system/chv-agent.service\n"
            "[Unit]\n"
            "# /etc/systemd/system/chv-agent.service\n"
            "[Unit]\n"
        )
        script = (
            "set -uo pipefail\n"
            'ok() { printf "OK %s\\n" "$*"; }\n'
            'bad() { printf "BAD %s\\n" "$*"; }\n'
            "systemctl() { "
            "  if [ \"${1:-}\" = cat ]; then printf '%s\\n' \"${CAT_OUTPUT:-}\"; "
            "  else return 1; fi; }\n"
            + function
            + "\n"
            'CAT_OUTPUT="$CLEAN" check_unit_fragment_source '
            "chv-agent /usr/lib/systemd/system/chv-agent.service\n"
            'CAT_OUTPUT="$SHADOWED" check_unit_fragment_source '
            "chv-agent /usr/lib/systemd/system/chv-agent.service\n"
        )
        env = dict(os.environ)
        env.update(CLEAN=clean, SHADOWED=shadowed)
        result = subprocess.run(
            ["bash", "-c", script],
            env=env,
            check=True,
            capture_output=True,
            text=True,
        )
        self.assertIn("OK systemctl cat chv-agent includes the vendor unit", result.stdout)
        self.assertIn(
            "OK systemctl cat chv-agent has no legacy /etc full-unit override",
            result.stdout,
        )
        self.assertIn(
            "BAD systemctl cat chv-agent still includes a legacy /etc "
            "full-unit override",
            result.stdout,
        )

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_release_tarball_ships_the_multi_host_role_helpers(self):
        # cluster-1.0 E01: a released tarball must be able to run
        # `install.sh --role=control-plane` and mint-node-bootstrap.sh without
        # a repository checkout. The assembler is the single source of truth
        # for the tarball layout, so assert its copy list and the helpers'
        # syntax/executable mode rather than building a full release artifact
        # (which needs release binaries and a UI build).
        assemble = (ROOT / "scripts/release/assemble-tarball.sh").read_text()
        self.assertIn('mkdir -p "${RELEASE_DIR}/scripts"', assemble)
        helpers = (
            "gen-multi-host-pki.sh",
            "gen-node-bootstrap-cert.sh",
            "mint-node-bootstrap.sh",
        )
        subprocess.run(
            ["bash", "-n", str(ROOT / "scripts/release/assemble-tarball.sh")],
            check=True,
        )
        with tempfile.TemporaryDirectory() as tmp:
            scripts_dest = pathlib.Path(tmp) / "scripts"
            scripts_dest.mkdir()
            for helper in helpers:
                pattern = re.compile(
                    r"install -m 0755 scripts/"
                    + re.escape(helper)
                    + r"\s+"
                    + re.escape('"${RELEASE_DIR}/scripts/"')
                )
                self.assertRegex(
                    assemble,
                    pattern,
                    f"assemble-tarball.sh must install {helper} 0755 under scripts/",
                )
                source = ROOT / "scripts" / helper
                subprocess.run(["bash", "-n", str(source)], check=True)
                # Prove the manifest's install command yields an executable
                # copy with the mode the installer will find in the tarball.
                subprocess.run(
                    ["install", "-m", "0755", str(source), str(scripts_dest)],
                    check=True,
                )
                self.assertEqual(
                    (scripts_dest / helper).stat().st_mode & 0o777,
                    0o755,
                    f"{helper} must be executable in the tarball",
                )

        installer = (ROOT / "scripts/install.sh").read_text()
        self.assertIn(
            '"${SCRIPT_DIR}/scripts/gen-multi-host-pki.sh"',
            installer,
            "install.sh must resolve the tarball's scripts/ helper directory",
        )
        mint = (ROOT / "scripts/mint-node-bootstrap.sh").read_text()
        self.assertIn(
            'GEN="${SCRIPT_DIR}/gen-node-bootstrap-cert.sh"',
            mint,
            "mint-node-bootstrap.sh must resolve its sibling generator",
        )

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_wipe_removes_identity_bound_core_state_but_keeps_other_agent_state(self):
        # Exercise the helper itself: only the identity-bound authority state
        # may disappear; certificates and anything else in the agent dir stay.
        source = (ROOT / "scripts/install.sh").read_text()
        helper = re.search(
            r"remove_agent_authority_state\(\) \{(.*?)\n\}", source, re.S
        ).group(0)
        with tempfile.TemporaryDirectory() as tmp:
            data = pathlib.Path(tmp) / "chv"
            agent = data / "agent"
            agent.mkdir(parents=True)
            for name in (
                "core.db",
                "core.db-wal",
                "core.db-shm",
                "core.db-journal",
                ".core.db.cellhv-runtime-authority.lease",
                "node-cache-v1.archive",
                ".node-cache-v1.archive.cellhv-authority.lock",
            ):
                (agent / name).write_text("state")
            # The managed enrollment identity (E01 role lane): retaining it
            # across --wipe made the agent adopt the retired generation and
            # enrollment fail closed with DecryptError.
            identity = agent / "identity" / "g1"
            identity.mkdir(parents=True)
            (identity / "current").write_text("generation")
            keep = agent / "agent.crt"
            keep.write_text("keep")
            script = (
                "set -euo pipefail\n"
                f"CHV_DATA_DIR='{data}'\n"
                f"{helper}\n"
                "remove_agent_authority_state\n"
            )
            subprocess.run(
                ["bash", "-c", script], check=True, capture_output=True, text=True
            )
            remaining = sorted(p.name for p in agent.iterdir())
        self.assertEqual(remaining, ["agent.crt"])

    def test_wipe_removes_disposable_monitoring_store(self):
        # #797: --wipe regenerates the node identity, so the monitoring
        # telemetry store keyed to the retired identity must not survive it.
        # It is disposable by design and belongs with cache/storage.
        installer = (ROOT / "scripts/install.sh").read_text()
        wipe_body = re.search(
            r"wipe_deployment\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        disposable = [
            line
            for line in wipe_body.splitlines()
            if line.strip().startswith("rm ") and "${CHV_DATA_DIR}/cache" in line
        ]
        self.assertEqual(len(disposable), 1, disposable)
        self.assertIn("${CHV_DATA_DIR}/storage", disposable[0])
        self.assertIn("${CHV_DATA_DIR}/monitoring", disposable[0])
        # The control plane and agent are stopped before the store is unlinked.
        self.assertLess(
            wipe_body.index("systemctl stop"),
            wipe_body.index("${CHV_DATA_DIR}/monitoring"),
        )
        # Wiping the DB without the migration set would leave files from a
        # newer release to run against the fresh store.
        self.assertIn('rm -rf "${CHV_MIGRATIONS_DIR}" "${CHV_MONITORING_MIGRATIONS_DIR}"', wipe_body)
        # The wipe-gated branch in clean_previous_install() is a second line
        # of defence when a caller skips wipe_deployment(); it must agree, and
        # the removal must stay inside the gate so a plain re-run keeps the
        # store. The second INSTALL_CHV_WIPE test in the function is that gate.
        clean_body = re.search(
            r"clean_previous_install\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        gates = re.findall(
            r'    if \[ "\$INSTALL_CHV_WIPE" = "1" \]; then\n(.*?)\n    fi',
            clean_body,
            re.S,
        )
        self.assertEqual(len(gates), 2, clean_body)
        self.assertIn('rm -rf "${CHV_DATA_DIR}/monitoring"', gates[1])

    def test_quick_install_upgrade_stops_services_before_replacing_binaries(self):
        # #1036/#1042: the control plane and agent must be the same build,
        # because only a same-build CP understands BOOT_DID_NOT_EXECUTE and
        # retains a materialised boot volume. dpkg/dnf do not stop services on
        # upgrade, so the documented quick-install re-run must stop all four
        # before the packages replace the running binaries.
        quick = (ROOT / "scripts/quick-install.sh").read_text()
        main_body = re.search(r"^main\(\) \{(.*?)^\}", quick, re.S | re.M)
        self.assertIsNotNone(main_body, "main() not found")
        body = main_body.group(1)
        check = body.index("check_existing_install")
        deps = body.index("install_dependencies")
        stop = body.index(
            "systemctl stop chv-agent chv-stord chv-nwd chv-controlplane"
        )
        install = body.index("\n    install_artifacts\n")
        self.assertLess(check, stop)
        self.assertLess(deps, stop)
        self.assertLess(stop, install, "services must stop before install_artifacts")
        guard = body[max(0, stop - 700):stop]
        # The stop decision must come from the actual per-unit state, not
        # FRESH_INSTALL: that flag is also set on the --force live-database
        # path, where the old units may still be running.
        self.assertIn('chv_unit_state="$(chv_unit_active_state "$chv_unit")"', guard)
        self.assertIn("cannot determine whether", guard)
        after = body[stop:install]
        self.assertIn('chv_unit_state="$(chv_unit_active_state "$chv_unit")"', after)
        self.assertIn("cannot determine whether ${chv_unit} stopped", after)
        self.assertIn("still active after stop", after)
        self.assertIn("fatal ", after)
        # The probe itself must fail closed on an unexpected/empty state.
        helper = re.search(
            r"^chv_unit_active_state\(\) \{(.*?)^\}", quick, re.S | re.M
        )
        self.assertIsNotNone(helper, "chv_unit_active_state() not found")
        helper_body = helper.group(1)
        self.assertIn("systemctl show -p ActiveState --value", helper_body)
        self.assertIn("activating | deactivating | reloading", helper_body)
        self.assertIn("return 1", helper_body)

        docs = " ".join((ROOT / "docs/install/upgrade.md").read_text().split())
        self.assertIn("(step 2), replace the packages", docs)
        self.assertIn(
            "`scripts/quick-install.sh` stops all four services on the upgrade "
            "path before installing the new packages",
            docs,
        )
        self.assertIn("required before replacing binaries", docs)

    def test_chv_unit_active_state_fails_closed_for_every_state(self):
        # Behavioral table for the probe that gates binary replacement. A
        # stubbed systemctl lets every state (and a failed query) run through
        # the real helper; a missing state arm or a swallowed failure would
        # otherwise reopen the mixed-build window.
        quick = (ROOT / "scripts/quick-install.sh").read_text()
        helper = re.search(
            r"^chv_unit_active_state\(\) \{(.*?)^\}", quick, re.S | re.M
        )
        self.assertIsNotNone(helper, "chv_unit_active_state() not found")
        script = (
            "chv_unit_active_state() {" + helper.group(1) + "}\n"
            "chv_unit_active_state chv-agent\n"
        )
        cases = [
            ("active", "0", "busy", 0),
            ("activating", "0", "busy", 0),
            ("deactivating", "0", "busy", 0),
            ("reloading", "0", "busy", 0),
            ("refreshing", "0", "busy", 0),
            ("maintenance", "0", "busy", 0),
            ("inactive", "0", "idle", 0),
            ("failed", "0", "idle", 0),
            # Unknown/empty successful output and a failed query are all
            # "cannot determine", never "safe to continue".
            ("unknown", "0", "", 1),
            ("", "0", "", 1),
            ("active", "1", "", 1),
        ]
        with tempfile.TemporaryDirectory() as td:
            bin_dir = pathlib.Path(td, "bin")
            bin_dir.mkdir()
            stub = bin_dir / "systemctl"
            stub.write_text(
                '#!/bin/sh\nprintf "%s\\n" "${STUB_STATE:-}"\nexit "${STUB_RC:-0}"\n'
            )
            stub.chmod(0o755)
            env = dict(os.environ)
            env["PATH"] = f"{bin_dir}:{env.get('PATH', os.defpath)}"
            for state, rc, want_out, want_rc in cases:
                env["STUB_STATE"] = state
                env["STUB_RC"] = rc
                result = subprocess.run(
                    ["bash", "-c", script],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(
                    result.returncode, want_rc, (state, rc, result.stderr)
                )
                self.assertEqual(result.stdout.strip(), want_out, (state, rc))

    def test_legacy_unit_allowlist_matches_all_historical_fixtures(self):
        # #1078: the cleanup allowlist is a frozen set of every unit body the
        # installers are known to have written into /etc/systemd/system. The
        # fixtures are generated from full git history (all canonical source
        # versions, standalone files copied by historical installers, and
        # the pre-#334 embedded heredocs), so this test proves the allowlist
        # and the exercised corpus cannot drift apart.
        helper = (ROOT / "packaging/scripts/lib/systemd-unit-layout.sh").read_text()
        allowlist = set(
            re.findall(
                r"^([0-9a-f]{64})  (chv-[a-z]+\.service)$", helper, re.M
            )
        )
        fixtures = sorted(
            (ROOT / "tests/fixtures/legacy-units").glob("chv-*.service.*")
        )
        self.assertGreaterEqual(len(fixtures), 69)
        seen = set()
        units_seen = set()
        for fixture in fixtures:
            unit, sep, expected_hash = fixture.name.rpartition(".")
            self.assertTrue(sep, fixture.name)
            actual_hash = hashlib.sha256(fixture.read_bytes()).hexdigest()
            self.assertEqual(actual_hash, expected_hash, fixture.name)
            seen.add((actual_hash, unit))
            units_seen.add(unit)
        self.assertEqual(seen, allowlist)
        self.assertEqual(
            units_seen,
            {
                "chv-controlplane.service",
                "chv-agent.service",
                "chv-stord.service",
                "chv-nwd.service",
            },
        )
        # Current canonical units must also be recognized: a fresh install
        # that later downgrades through an older installer must still clean.
        for directory in ("packaging/systemd", "docs/examples/systemd"):
            for unit in units_seen:
                digest = hashlib.sha256((ROOT / directory / unit).read_bytes()).hexdigest()
                self.assertIn((digest, unit), allowlist, f"{directory}/{unit}")

    def test_install_sh_units_use_vendor_dir_and_preserve_modified_legacy(self):
        units = ("chv-controlplane", "chv-agent", "chv-stord", "chv-nwd")
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            extract = root / "extract"
            etc = root / "etc"
            vendor = root / "vendor"
            state = root / "state"
            tmpfiles = root / "tmpfiles"
            bin_dir = root / "bin"
            for directory in (extract / "systemd", extract / "tmpfiles", etc, vendor, state, tmpfiles, bin_dir):
                directory.mkdir(parents=True, exist_ok=True)
            for unit in units:
                shutil.copy(
                    ROOT / f"packaging/systemd/{unit}.service",
                    extract / "systemd" / f"{unit}.service",
                )
                shutil.copy(
                    extract / "systemd" / f"{unit}.service",
                    etc / f"{unit}.service",
                )
            shutil.copy(
                ROOT / "packaging/tmpfiles/chv-node.conf",
                extract / "tmpfiles/chv-node.conf",
            )
            with (etc / "chv-nwd.service").open("a") as fh:
                fh.write("\n# operator override\n")
            systemctl_log = root / "systemctl.log"
            (bin_dir / "systemctl").write_text(
                '#!/bin/sh\necho "systemctl $*" >> "$SYSTEMCTL_LOG"\n'
            )
            (bin_dir / "systemd-tmpfiles").write_text("#!/bin/sh\nexit 0\n")
            for tool in ("systemctl", "systemd-tmpfiles"):
                (bin_dir / tool).chmod(0o755)
            env = dict(os.environ)
            env.update(
                PATH=f"{bin_dir}:{env.get('PATH', os.defpath)}",
                CHV_HOST_ETC=str(root / "host-etc"),
                CHV_SYSTEMD_ETC_DIR=str(etc),
                CHV_SYSTEMD_VENDOR_DIR=str(vendor),
                CHV_SYSTEMD_STATE_DIR=str(state),
                CHV_TMPFILES_DIR=str(tmpfiles),
                SYSTEMCTL_LOG=str(systemctl_log),
            )
            env["CHV_TEST_INSTALLER"] = str(ROOT / "scripts/install.sh")
            env["CHV_TEST_EXTRACT"] = str(extract)
            script = (
                'source "$CHV_TEST_INSTALLER"\n'
                'EXTRACT_DIR="$CHV_TEST_EXTRACT"\n'
                "install_systemd_services\n"
            )
            result = subprocess.run(
                ["bash", "-c", script],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for unit in units:
                self.assertTrue((vendor / f"{unit}.service").is_file(), unit)
                self.assertTrue((state / f"{unit}.service").is_file(), unit)
                self.assertEqual(
                    (vendor / f"{unit}.service").read_bytes(),
                    (ROOT / f"packaging/systemd/{unit}.service").read_bytes(),
                    unit,
                )
            self.assertTrue((state / "systemd-unit-layout.sh").is_file())
            self.assertEqual(
                sorted(path.name for path in etc.glob("chv-*.service")),
                ["chv-nwd.service"],
                "only the operator-modified legacy unit may remain",
            )
            self.assertIn("preserving the local unit", result.stderr)
            self.assertIn("daemon-reload", systemctl_log.read_text())
            self.assertTrue((tmpfiles / "chv-node.conf").is_file())

    def test_quick_install_tarball_units_use_vendor_dir_and_preserve_modified(self):
        units = ("chv-controlplane", "chv-agent", "chv-stord", "chv-nwd")
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            extract = root / "extract"
            etc = root / "etc"
            vendor = root / "vendor"
            state = root / "state"
            tmpfiles = root / "tmpfiles"
            bin_dir = root / "bin"
            for directory in (extract / "systemd", extract / "tmpfiles", etc, vendor, state, tmpfiles, bin_dir):
                directory.mkdir(parents=True, exist_ok=True)
            for unit in units:
                shutil.copy(
                    ROOT / f"packaging/systemd/{unit}.service",
                    extract / "systemd" / f"{unit}.service",
                )
                shutil.copy(
                    extract / "systemd" / f"{unit}.service",
                    etc / f"{unit}.service",
                )
            shutil.copy(
                ROOT / "packaging/tmpfiles/chv-node.conf",
                extract / "tmpfiles/chv-node.conf",
            )
            with (etc / "chv-agent.service").open("a") as fh:
                fh.write("\n# operator override\n")
            systemctl_log = root / "systemctl.log"
            (bin_dir / "systemctl").write_text(
                '#!/bin/sh\necho "systemctl $*" >> "$SYSTEMCTL_LOG"\n'
            )
            (bin_dir / "systemd-tmpfiles").write_text("#!/bin/sh\nexit 0\n")
            for tool in ("systemctl", "systemd-tmpfiles"):
                (bin_dir / tool).chmod(0o755)
            env = dict(os.environ)
            env.update(
                PATH=f"{bin_dir}:{env.get('PATH', os.defpath)}",
                CHV_SYSTEMD_ETC_DIR=str(etc),
                CHV_SYSTEMD_VENDOR_DIR=str(vendor),
                CHV_SYSTEMD_STATE_DIR=str(state),
                CHV_TMPFILES_DIR=str(tmpfiles),
                SYSTEMCTL_LOG=str(systemctl_log),
            )
            env["CHV_TEST_INSTALLER"] = str(ROOT / "scripts/quick-install.sh")
            env["CHV_TEST_EXTRACT"] = str(extract)
            script = (
                'source "$CHV_TEST_INSTALLER"\n'
                'install_tarball_systemd_units "$CHV_TEST_EXTRACT"\n'
            )
            result = subprocess.run(
                ["bash", "-c", script],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for unit in units:
                self.assertTrue((vendor / f"{unit}.service").is_file(), unit)
                self.assertTrue((state / f"{unit}.service").is_file(), unit)
            self.assertEqual(
                sorted(path.name for path in etc.glob("chv-*.service")),
                ["chv-agent.service"],
                "only the operator-modified legacy unit may remain",
            )
            self.assertIn("preserving the local unit", result.stderr)
            self.assertIn("daemon-reload", systemctl_log.read_text())

    def test_package_scripts_clean_legacy_shadows_without_recursion(self):
        postinstall = (ROOT / "packaging/scripts/postinstall.sh").read_text()
        postremove = (ROOT / "packaging/scripts/postremove.sh").read_text()
        for package in ("chv-controlplane", "chv-node"):
            self.assertIn(
                f"/usr/lib/chv/{package}/chv-clean-legacy-units.sh",
                postinstall,
            )
            nfpm = (ROOT / f"packaging/nfpm/{package}.yaml").read_text()
            self.assertIn(
                "dst: /usr/lib/chv/" + package + "/systemd-unit-layout.sh",
                nfpm,
            )
            self.assertIn(
                "dst: /usr/lib/chv/" + package + "/chv-clean-legacy-units.sh",
                nfpm,
            )
        self.assertIn('"$_chv_unit_cleanup" || true', postinstall)
        # postinstall runs inside dpkg/rpm; it must never invoke a package
        # manager (recursive dpkg locks / rpm ts state are unsafe).
        for forbidden in (
            "apt-get install",
            "apt-get remove",
            "apt install",
            "dpkg -i",
            "dpkg -r",
            "rpm -i",
            "rpm -e",
            "yum install",
            "dnf install",
        ):
            self.assertNotIn(forbidden, postinstall)
            self.assertNotIn(forbidden, postremove)
        # Package removal restores tarball-owned vendor units only when the
        # vendor path is absent; it never overwrites another owner's file.
        self.assertIn("CHV_SYSTEMD_STATE_DIR", postremove)
        self.assertIn('[ -e "$_chv_path" ] || [ -L "$_chv_path" ]', postremove)
        self.assertIn('cp -a "$_chv_saved" "$_chv_path"', postremove)

    def test_package_postremove_restores_only_missing_tarball_units(self):
        units = ("chv-controlplane", "chv-agent", "chv-stord", "chv-nwd")
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            vendor = root / "vendor"
            state = root / "state"
            bin_dir = root / "bin"
            vendor.mkdir()
            state.mkdir()
            bin_dir.mkdir()
            for unit in units:
                shutil.copy(
                    ROOT / f"packaging/systemd/{unit}.service",
                    state / f"{unit}.service",
                )
            # An existing vendor file belongs to another package/admin and
            # must not be overwritten by the restore.
            (vendor / "chv-agent.service").write_text("# other owner\n")
            (bin_dir / "systemctl").write_text("#!/bin/sh\nexit 0\n")
            (bin_dir / "systemctl").chmod(0o755)
            env = dict(os.environ)
            env.update(
                PATH=f"{bin_dir}:{env.get('PATH', os.defpath)}",
                CHV_SYSTEMD_VENDOR_DIR=str(vendor),
                CHV_SYSTEMD_STATE_DIR=str(state),
            )
            result = subprocess.run(
                ["sh", str(ROOT / "packaging/scripts/postremove.sh")],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for unit in ("chv-controlplane", "chv-stord", "chv-nwd"):
                self.assertEqual(
                    (vendor / f"{unit}.service").read_bytes(),
                    (state / f"{unit}.service").read_bytes(),
                    unit,
                )
            self.assertEqual(
                (vendor / "chv-agent.service").read_text(), "# other owner\n"
            )

    def test_removal_paths_terminate_vms_left_running_by_the_agent(self):
        # `KillMode=process` lets VMMs outlive chv-agent by design, so every
        # final removal path (install.sh wipe/uninstall, quick-install
        # --uninstall, package remove/purge) must stop the survivors itself.
        # Otherwise removal leaves orphaned guests with their taps and
        # nftables state behind.
        installer = (ROOT / "scripts/install.sh").read_text()
        quick = (ROOT / "scripts/quick-install.sh").read_text()
        preremove = (ROOT / "packaging/scripts/preremove.sh").read_text()

        self.assertIn("list_chv_vmm_processes()", installer)
        runtime_body = re.search(
            r"list_chv_runtime_processes\(\) \{(.*?)\n\}", installer, re.S
        )
        self.assertIsNotNone(runtime_body)
        self.assertIn("list_chv_vmm_processes", runtime_body.group(1))

        wipe_body = re.search(r"wipe_deployment\(\) \{(.*?)\n\}", installer, re.S)
        self.assertIsNotNone(wipe_body)
        wipe_body = wipe_body.group(1)
        self.assertIn("remove_running_chv_vmms", wipe_body)
        # The agent must be down before its VMMs are signalled, or it would
        # reconcile them straight back; storage/network stop last.
        self.assertLess(wipe_body.index("chv-agent"), wipe_body.index("remove_running_chv_vmms"))
        self.assertLess(wipe_body.index("remove_running_chv_vmms"), wipe_body.index("chv-stord"))

        clean_body = re.search(
            r"clean_previous_install\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        self.assertIn("remove_running_chv_vmms", clean_body)
        self.assertLess(clean_body.index("chv-agent"), clean_body.index("remove_running_chv_vmms"))
        self.assertLess(clean_body.index("remove_running_chv_vmms"), clean_body.index("chv-stord"))

        uninstall_body = re.search(r"^uninstall\(\) \{(.*?)^\}", quick, re.S | re.M)
        self.assertIsNotNone(uninstall_body)
        uninstall_body = uninstall_body.group(1)
        self.assertIn("terminate_chv_vmms", uninstall_body)
        self.assertLess(uninstall_body.index("chv-agent"), uninstall_body.index("terminate_chv_vmms"))
        self.assertLess(uninstall_body.index("terminate_chv_vmms"), uninstall_body.index("chv-stord"))

        # Package removal is final, but an upgrade must leave running VMs
        # alone for the restarted agent to adopt.
        self.assertIn('if [ "$ACTION" = "remove" ]', preremove)
        remove_branch = preremove.split('if [ "$ACTION" = "remove" ]', 1)[1]
        self.assertIn("kill -TERM $vmm_pids", remove_branch)
        self.assertIn("kill -KILL $vmm_pids", remove_branch)

        # A timed-out/SIGKILLed stop leaves the unit in systemd's in-memory
        # "failed" set even after its file is gone; complete removal clears it.
        for body in (wipe_body, clean_body, uninstall_body):
            self.assertIn("reset-failed", body)
        self.assertIn("reset-failed", remove_branch)

    def test_removal_paths_tear_down_chv_owned_host_network_state(self):
        # nwd's bridges, netns, taps and per-network nftables tables are host
        # state outside /var/lib/chv. Package removal, quick-install
        # --uninstall, and install.sh wipe must remove them themselves:
        # "network residue that survives documented cleanup" is blocker-class
        # in the field plan (§6.9).
        installer = (ROOT / "scripts/install.sh").read_text()
        quick = (ROOT / "scripts/quick-install.sh").read_text()
        preremove = (ROOT / "packaging/scripts/preremove.sh").read_text()
        for relative, text in (
            ("scripts/install.sh", installer),
            ("scripts/quick-install.sh", quick),
            ("packaging/scripts/preremove.sh", preremove),
        ):
            self.assertIn("delete_chv_network_state()", text, relative)
            self.assertIn("remove_chv_bridge_and_nat()", text, relative)
            self.assertIn("chv_bridge_name_for_network()", text, relative)
            # Only the CHV-owned `chv-` nft namespace may be swept; `chvhs-*`
            # host-safety test tables are not ours to delete.
            self.assertIn("table inet chv-", text, relative)
            # The removal copies must not drift: each tears down the live
            # MASQUERADE rule and the persisted config that recreates it.
            self.assertIn("iptables -t nat -D POSTROUTING", text, relative)
            self.assertIn("sysctl.d/99-chv-forward.conf", text, relative)
            self.assertIn('CHV_IPTABLES_RULES_V4:-${CHV_HOST_ETC}/iptables/rules.v4', text, relative)

        clean_body = re.search(
            r"clean_previous_install\(\) \{(.*?)\n\}", installer, re.S
        ).group(1)
        self.assertIn("delete_chv_network_state", clean_body)
        wipe_body = re.search(r"wipe_deployment\(\) \{(.*?)\n\}", installer, re.S).group(1)
        self.assertIn("delete_chv_network_state", wipe_body)
        # The database is the most complete source of network ids; tear down
        # before the wipe deletes it.
        self.assertLess(
            wipe_body.index("delete_chv_network_state"), wipe_body.index("controlplane.db")
        )

        uninstall_body = re.search(r"^uninstall\(\) \{(.*?)^\}", quick, re.S | re.M).group(1)
        # nwd must be down before its bridges/netns are deleted, and the
        # teardown must precede both the data purge and the package removal
        # that deletes the database.
        self.assertLess(uninstall_body.index("chv-nwd"), uninstall_body.index("delete_chv_network_state"))
        self.assertLess(uninstall_body.index("delete_chv_network_state"), uninstall_body.index("ARG_PURGE"))
        # The install.sh (qualified) layout owns the UI tree and nginx site;
        # a complete uninstall must not leave a stale enabled site behind.
        self.assertIn("/opt/chv", uninstall_body)
        self.assertIn("/etc/nginx/sites-enabled/chv", uninstall_body)

        before_remove, remove_branch = preremove.split('if [ "$ACTION" = "remove" ]', 1)
        self.assertNotIn("\n    delete_chv_network_state\n", before_remove)
        self.assertIn("\n    delete_chv_network_state\n", remove_branch)

    @unittest.skipUnless(shutil.which("bash") and shutil.which("sh"), "shells required")
    def test_bridge_name_derivation_shell_vectors(self):
        # The shells reimplement chv_common::bridge_name_for_network (the
        # kernel caps device names at 15 chars; long ids keep an 8-char prefix
        # plus a 4-hex FNV-1a suffix). The Rust side owns the same vectors in
        # crates/chv-common/src/lib.rs; these assertions pin the sh copies.
        # A drift here deletes nothing or the wrong device.
        vectors = {
            "default": "chvbr0",
            "0b7f28f0": "br-0b7f28f0",
            "63b27631c9c92fda4a43351c5aeeba21": "br-63b276315a70",
        }
        for relative, shell in (
            ("scripts/install.sh", "bash"),
            ("scripts/quick-install.sh", "bash"),
            ("packaging/scripts/preremove.sh", "sh"),
        ):
            text = (ROOT / relative).read_text()
            match = re.search(r"chv_bridge_name_for_network\(\) \{(.*?)\n\}", text, re.S)
            self.assertIsNotNone(match, relative)
            function = "chv_bridge_name_for_network() {" + match.group(1) + "\n}"
            for network_id, expected in vectors.items():
                result = subprocess.run(
                    [shell, "-c", function + '\nchv_bridge_name_for_network "$1"', "_", network_id],
                    capture_output=True,
                    text=True,
                    check=True,
                )
                self.assertEqual(result.stdout.strip(), expected, f"{relative}: {network_id}")

    @unittest.skipUnless(shutil.which("bash"), "bash is required to exercise the cleanup")
    def test_network_cleanup_deletes_only_chv_owned_state(self):
        # Exercise every shipped copy of the removal teardown. install.sh and
        # quick-install.sh are bash; preremove.sh must also run under dash,
        # which is what dpkg invokes. Each case gets a fresh sandbox so the
        # fakes cannot leak state between runs.
        bash = shutil.which("bash")
        cases = [
            ("scripts/install.sh", bash),
            ("scripts/quick-install.sh", bash),
        ]
        posix_shell = shutil.which("dash") or shutil.which("sh")
        if posix_shell:
            cases.append(("packaging/scripts/preremove.sh", posix_shell))
        # preremove.sh ships as POSIX sh, but running the same functions
        # under bash+pipefail pins the `|| true` guards that keep a failing
        # nft/ip/route lookup from aborting the teardown.
        if bash:
            cases.append(("packaging/scripts/preremove.sh", bash))
        for relative, shell in cases:
            with self.subTest(script=relative, shell=os.path.basename(shell)):
                self._exercise_network_cleanup(relative, shell)

    def _exercise_network_cleanup(self, relative, shell):
        # Run the shipped functions against fake ip/nft/sqlite3/iptables and a
        # redirected CHV_HOST_ETC, so the test can never touch the real host's
        # bridges, namespaces, firewall, or networkd config.
        source = (ROOT / relative).read_text()
        functions = "\n".join(
            re.search(rf"^{name}\(\) \{{.*?\n\}}", source, re.S | re.M).group(0)
            for name in (
                "chv_bridge_name_for_network",
                "chv_network_ids",
                "chv_network_cidr",
                "remove_chv_bridge_and_nat",
                "delete_chv_network_state",
            )
        )

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            log = tmp_path / "calls.log"
            log.write_text("")
            iptables_state = tmp_path / "iptables.state"
            # Both CHV NAT forms, live in the kernel table, for the baseline
            # bridge, the two hex-id networks, and an operator-chosen id.
            iptables_state.write_text(
                "POSTROUTING -s 10.200.0.0/24 ! -d 10.200.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.200.0.0/24 ! -o chvbr0 -j MASQUERADE\n"
                "POSTROUTING -s 10.201.0.0/24 ! -d 10.201.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.202.0.0/24 ! -d 10.202.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.203.0.0/24 ! -d 10.203.0.0/24 -j MASQUERADE\n"
                # `br-gone` is absent from the live links below, so only the
                # NAT rules that still name it can identify the CIDR.
                "POSTROUTING -s 10.204.0.0/24 ! -d 10.204.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.204.0.0/24 ! -o br-gone -j MASQUERADE\n"
                # `br-multi` carries two historical `! -o` rules; both CIDRs
                # must be recovered, not just the first.
                "POSTROUTING -s 10.207.0.0/24 ! -d 10.207.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.207.0.0/24 ! -o br-multi -j MASQUERADE\n"
                "POSTROUTING -s 10.208.0.0/24 ! -d 10.208.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.208.0.0/24 ! -o br-multi -j MASQUERADE\n"
                # `br-mix` has a live route (10.209) plus a stale historical
                # `! -o` rule for 10.210: both must be cleaned, so the sources
                # are unioned rather than tried in priority order.
                "POSTROUTING -s 10.209.0.0/24 ! -d 10.209.0.0/24 -j MASQUERADE\n"
                "POSTROUTING -s 10.210.0.0/24 ! -o br-mix -j MASQUERADE\n"
            )

            # A persisted-rules file with CHV lines and one that belongs to
            # something else: only the former may be removed.
            rules = tmp_path / "rules.v4"
            rules.write_text(
                "*nat\n"
                "-A POSTROUTING -s 10.200.0.0/24 ! -d 10.200.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.200.0.0/24 ! -o chvbr0 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.201.0.0/24 ! -d 10.201.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.203.0.0/24 ! -d 10.203.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.204.0.0/24 ! -d 10.204.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.204.0.0/24 ! -o br-gone -j MASQUERADE\n"
                "-A POSTROUTING -s 10.207.0.0/24 ! -d 10.207.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.207.0.0/24 ! -o br-multi -j MASQUERADE\n"
                "-A POSTROUTING -s 10.208.0.0/24 ! -d 10.208.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.208.0.0/24 ! -o br-multi -j MASQUERADE\n"
                "-A POSTROUTING -s 10.209.0.0/24 ! -d 10.209.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.210.0.0/24 ! -o br-mix -j MASQUERADE\n"
                "-A POSTROUTING -s 10.9.9.0/24 -j MASQUERADE\n"
                "COMMIT\n"
            )

            etc = tmp_path / "etc"
            networkd = etc / "systemd/network"
            networkd.mkdir(parents=True)
            (networkd / "10-chvbr0.netdev").write_text("[NetDev]\nName=chvbr0\n")
            (networkd / "11-chvbr0.network").write_text("[Match]\nName=chvbr0\n")
            (networkd / "12-ens19.network").write_text("[Network]\nBridge=chvbr0\n")
            (networkd / "12-eth9.network").write_text("[Network]\nBridge=otherbr\n")
            ifupdown = etc / "network/interfaces.d"
            ifupdown.mkdir(parents=True)
            (ifupdown / "chvbr0").write_text("auto chvbr0\n")
            sysctl = etc / "sysctl.d"
            sysctl.mkdir(parents=True)
            (sysctl / "99-chv-forward.conf").write_text("net.ipv4.ip_forward=1\n")

            links = tmp_path / "links"
            links.write_text(
                "tap-1234abcd\ntap-deadbeef\ntap-cafebabe\n"
                "br-63b276315a70\nbr-0b7f28f0\nbr-net1\nbr-multi\nbr-mix\n"
                "chvbr0\nens19\n"
            )
            ip = bin_dir / "ip"
            ip.write_text(
                "#!/bin/bash\n"
                f"printf 'ip %s\\n' \"$*\" >> {log}\n"
                f"links={links}\n"
                'args="$*"\n'
                'case "$args" in\n'
                '  "netns list") printf \'%s\\n\' ns-63b27631c9c92fda4a43351c5aeeba21 '
                "ns-default ns-net1 ns-gone ns-other ;;\n"
                '  "-o -4 route show dev "*" proto kernel scope link")\n'
                '    dev="${args#-o -4 route show dev }"\n'
                '    dev="${dev% proto kernel scope link}"\n'
                '    grep -Fxq "$dev" "$links" || exit 1\n'
                '    case "$dev" in\n'
                "      br-63b276315a70) printf '%s\\n' '10.201.0.0/24 proto kernel scope link src 10.201.0.1' ;;\n"
                "      br-0b7f28f0) printf '%s\\n' '10.202.0.0/24 proto kernel scope link src 10.202.0.1' ;;\n"
                "      br-net1) printf '%s\\n' '10.203.0.0/24 proto kernel scope link src 10.203.0.1' ;;\n"
                "      br-mix) printf '%s\\n' '10.209.0.0/24 proto kernel scope link src 10.209.0.1' ;;\n"
                "      chvbr0) printf '%s\\n' '10.200.0.0/24 proto kernel scope link src 10.200.0.1' ;;\n"
                '      *) exit 1 ;;\n'
                '    esac ;;\n'
                '  "-o link show master "*)\n'
                '    dev="${args#-o link show master }"\n'
                '    grep -Fxq "$dev" "$links" || exit 1\n'
                '    case "$dev" in\n'
                "      br-63b276315a70) printf '%s\\n' '9: tap-1234abcd@if5: <BROADCAST> mtu 1500 master br-63b276315a70' "
                "'10: ens19: <BROADCAST> mtu 1500 master br-63b276315a70' ;;\n"
                "      br-0b7f28f0) printf '%s\\n' '11: tap-deadbeef@if7: <BROADCAST> mtu 1500 master br-0b7f28f0' ;;\n"
                "      br-net1) printf '%s\\n' '12: tap-cafebabe@if9: <BROADCAST> mtu 1500 master br-net1' ;;\n"
                '      *) : ;;\n'
                '    esac ;;\n'
                '  "link del dev "*)\n'
                '    dev="${args#link del dev }"\n'
                '    grep -Fxv "$dev" "$links" > "$links.tmp" || true\n'
                '    mv "$links.tmp" "$links" ;;\n'
                '  *) : ;;\n'
                "esac\n"
            )
            nft = bin_dir / "nft"
            nft.write_text(
                "#!/bin/bash\n"
                f"printf 'nft %s\\n' \"$*\" >> {log}\n"
                'if [ "$1 $2" = "list tables" ]; then\n'
                "  printf '%s\\n' 'table inet chv-63b27631c9c92fda4a43351c5aeeba21' "
                "'table inet chv-0b7f28f0' 'table inet chv-default' 'table inet chv-net1' "
                "'table inet chv-gone' 'table inet chv-multi' 'table inet chv-mix' "
                "'table inet chvhs-deadbeef' 'table ip filter'\n"
                "fi\n"
            )
            sqlite3 = bin_dir / "sqlite3"
            sqlite3.write_text(
                "#!/bin/bash\n" f"printf 'sqlite3 %s\\n' \"$*\" >> {log}\n"
            )
            iptables = bin_dir / "iptables"
            iptables.write_text(
                "#!/bin/bash\n"
                f"printf 'iptables %s\\n' \"$*\" >> {log}\n"
                'action="$3"\n'
                "shift 3\n"
                'rule="$*"\n'
                'case "$action" in\n'
                f'  -C) grep -Fxq "$rule" {iptables_state} ;;\n'
                f"  -A) grep -Fxq \"$rule\" {iptables_state} || printf '%s\\\\n' \"$rule\" >> {iptables_state} ;;\n"
                "  -D)\n"
                f'    grep -Fxq "$rule" {iptables_state} || exit 1\n'
                f'    grep -Fxv "$rule" {iptables_state} > {iptables_state}.tmp || true\n'
                f'    mv {iptables_state}.tmp {iptables_state}\n'
                "    ;;\n"
                f"  -S) sed 's/^/-A /' {iptables_state} ;;\n"
                "esac\n"
            )
            for tool in (ip, nft, sqlite3, iptables):
                tool.chmod(0o755)

            # Never let the teardown call the host's real
            # netfilter-persistent, which would rewrite the host's persisted
            # iptables rules.
            netfilter_persistent = bin_dir / "netfilter-persistent"
            netfilter_persistent.write_text(
                "#!/bin/bash\n"
                f"printf 'netfilter-persistent %s\\n' \"$*\" >> {log}\n"
            )
            netfilter_persistent.chmod(0o755)

            pipefail = "-o pipefail" if "bash" in (shell or "") else ""
            script = (
                f"set -eu {pipefail}\n".replace("  ", " ")
                + 'cmd_exists() { command -v "$1" >/dev/null 2>&1; }\n'
                'have() { command -v "$1" >/dev/null 2>&1; }\n'
                "CHV_DB_PATH=/nonexistent.db\n"
                "CHV_USER=chv-no-such-user\n"
                "INSTALL_CHV_BRIDGE_NAME=chvbr0\n"
                "INSTALL_CHV_BRIDGE_CIDR=10.200.0.1/24\n"
                f"CHV_HOST_ETC='{etc}'\n"
                f"CHV_IPTABLES_RULES_V4='{rules}'\n"
                f"{functions}\n"
                "delete_chv_network_state\n"
            )
            env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}")
            subprocess.run(
                [shell, "-c", script],
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )
            calls = log.read_text()
            persisted = rules.read_text()
            remaining = sorted(p.name for p in networkd.iterdir())
            ifupdown_remaining = sorted(p.name for p in ifupdown.iterdir())
            sysctl_remaining = sorted(p.name for p in sysctl.iterdir())

        for expected in (
            "ip link del dev tap-1234abcd",
            "ip link del dev tap-deadbeef",
            "ip link del dev tap-cafebabe",
            "ip link del dev br-63b276315a70",
            "ip link del dev br-0b7f28f0",
            "ip link del dev br-net1",
            "ip netns del ns-63b27631c9c92fda4a43351c5aeeba21",
            "ip netns del ns-default",
            "ip netns del ns-net1",
            "ip netns del ns-gone",
            "ip netns del ns-multi",
            "ip netns del ns-mix",
            "nft delete table inet chv-63b27631c9c92fda4a43351c5aeeba21",
            "nft delete table inet chv-0b7f28f0",
            "nft delete table inet chv-default",
            "nft delete table inet chv-net1",
            "nft delete table inet chv-gone",
            "nft delete table inet chv-multi",
            "nft delete table inet chv-mix",
            "ip link del dev chvbr0",
            # Live NAT rules are deleted in both historical forms.
            "iptables -t nat -D POSTROUTING -s 10.200.0.0/24 ! -d 10.200.0.0/24 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.200.0.0/24 ! -o chvbr0 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.201.0.0/24 ! -d 10.201.0.0/24 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.203.0.0/24 ! -d 10.203.0.0/24 -j MASQUERADE",
            # `br-gone` has no live route: the CIDR is recovered from the
            # surviving rule that still names the bridge.
            "iptables -t nat -D POSTROUTING -s 10.204.0.0/24 ! -d 10.204.0.0/24 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.204.0.0/24 ! -o br-gone -j MASQUERADE",
            # Two CIDRs survive for one bridge: both are recovered.
            "iptables -t nat -D POSTROUTING -s 10.207.0.0/24 ! -d 10.207.0.0/24 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.207.0.0/24 ! -o br-multi -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.208.0.0/24 ! -d 10.208.0.0/24 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.208.0.0/24 ! -o br-multi -j MASQUERADE",
            # A live route and a stale `! -o` rule for the same bridge: both
            # CIDRs are cleaned.
            "iptables -t nat -D POSTROUTING -s 10.209.0.0/24 ! -d 10.209.0.0/24 -j MASQUERADE",
            "iptables -t nat -D POSTROUTING -s 10.210.0.0/24 ! -o br-mix -j MASQUERADE",
            # The persisted rules are re-saved through the fake, never the
            # host's real netfilter-persistent.
            "netfilter-persistent save",
        ):
            self.assertIn(expected, calls, relative)
        for forbidden in (
            "ip link del dev ens19",
            "ns-other",
            "chvhs-deadbeef",
            "iptables -t nat -D POSTROUTING -s 10.9.9.0/24",
        ):
            self.assertNotIn(forbidden, calls, relative)

        # Only the CHV rules disappear from the persisted file.
        self.assertNotIn("10.200.0.0/24", persisted, relative)
        self.assertNotIn("10.201.0.0/24", persisted, relative)
        self.assertNotIn("10.203.0.0/24", persisted, relative)
        self.assertNotIn("10.204.0.0/24", persisted, relative)
        self.assertNotIn("10.207.0.0/24", persisted, relative)
        self.assertNotIn("10.208.0.0/24", persisted, relative)
        self.assertNotIn("10.209.0.0/24", persisted, relative)
        self.assertNotIn("10.210.0.0/24", persisted, relative)
        self.assertIn("-A POSTROUTING -s 10.9.9.0/24 -j MASQUERADE", persisted, relative)

        # Bridging config that would recreate the CHV bridge is gone; another
        # bridge's drop-in and the uplink's non-CHV config are untouched.
        self.assertEqual(remaining, ["12-eth9.network"], relative)
        self.assertEqual(ifupdown_remaining, [], relative)
        self.assertEqual(sysctl_remaining, [], relative)

    @unittest.skipUnless(
        shutil.which("bash") and shutil.which("sh"), "shells required"
    )
    def test_network_cleanup_uses_database_ids_and_upgrade_is_a_noop(self):
        # The database is the only source that knows about a network whose
        # nft table and namespace are already gone. Exercise it for every
        # shipped copy, then prove the package upgrade path touches nothing.
        cases = [
            ("scripts/install.sh", shutil.which("bash")),
            ("scripts/quick-install.sh", shutil.which("bash")),
        ]
        posix_shell = shutil.which("dash") or shutil.which("sh")
        if posix_shell:
            cases.append(("packaging/scripts/preremove.sh", posix_shell))
        for relative, shell in cases:
            with self.subTest(script=relative):
                self._exercise_database_id_source(relative, shell)
        self._assert_install_baseline_cidr_fallback()
        self._assert_preremove_upgrade_is_a_noop()

    def _exercise_database_id_source(self, relative, shell):
        source = (ROOT / relative).read_text()
        functions = "\n".join(
            re.search(rf"^{name}\(\) \{{.*?\n\}}", source, re.S | re.M).group(0)
            for name in (
                "chv_bridge_name_for_network",
                "chv_network_ids",
                "chv_network_cidr",
                "remove_chv_bridge_and_nat",
                "delete_chv_network_state",
            )
        )

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            log = tmp_path / "calls.log"
            log.write_text("")
            db = tmp_path / "controlplane.db"
            db.write_text("")  # existence is what chv_network_ids checks
            rules = tmp_path / "rules.v4"
            # Only the current `! -d` form survives for `gonecur`, so no rule
            # names its bridge and the route lookup fails: the database hint
            # is the only remaining source of the CIDR.
            rules.write_text(
                "*nat\n"
                "-A POSTROUTING -s 10.205.0.0/24 ! -d 10.205.0.0/24 -j MASQUERADE\n"
                "-A POSTROUTING -s 10.9.9.0/24 -j MASQUERADE\n"
                "COMMIT\n"
            )
            iptables_state = tmp_path / "iptables.state"
            iptables_state.write_text(
                "POSTROUTING -s 10.205.0.0/24 ! -d 10.205.0.0/24 -j MASQUERADE\n"
            )
            etc = tmp_path / "etc"
            (etc / "sysctl.d").mkdir(parents=True)
            (etc / "sysctl.d/99-chv-forward.conf").write_text(
                "net.ipv4.ip_forward=1\n"
            )

            # No nft tables and no namespaces are reported, so `dbonly` and
            # `gonecur` can only come from the database. Every link lookup
            # fails, like iproute2 on a removed bridge.
            ip = bin_dir / "ip"
            ip.write_text(
                "#!/bin/bash\n"
                f"printf 'ip %s\\n' \"$*\" >> {log}\n"
                'case "$*" in\n'
                "  'netns list') printf '%s\\n' ns-other ;;\n"
                "  *) exit 1 ;;\n"
                "esac\n"
            )
            nft = bin_dir / "nft"
            nft.write_text(
                "#!/bin/bash\n"
                f"printf 'nft %s\\n' \"$*\" >> {log}\n"
                'if [ "$1 $2" = "list tables" ]; then\n'
                "  printf '%s\\n' 'table inet filter'\n"
                "fi\n"
            )
            sqlite3 = bin_dir / "sqlite3"
            sqlite3.write_text(
                "#!/bin/bash\n"
                f"printf 'sqlite3 %s\\n' \"$*\" >> {log}\n"
                'query="$*"\n'
                'case "$query" in\n'
                "  *\"SELECT cidr FROM network_desired_state WHERE network_id = 'gonecur'\"*)\n"
                "    printf '%s\\n' 10.205.0.0/24 ;;\n"
                "  *\"SELECT cidr FROM network_desired_state WHERE network_id = 'default'\"*)\n"
                "    printf '%s\\n' 10.200.0.0/24 ;;\n"
                "  *\"SELECT cidr FROM network_desired_state WHERE network_id = 'badcidr'\"*)\n"
                "    printf '%s\\n' '10.211.0.0/24; touch /tmp/chv-pwned' ;;\n"
                '  *"SELECT network_id FROM network_desired_state"*)\n'
                "    printf '%s\\n' dbonly gonecur badcidr ;;\n"
                "  *) : ;;\n"
                "esac\n"
            )
            iptables = bin_dir / "iptables"
            iptables.write_text(
                "#!/bin/bash\n"
                f"printf 'iptables %s\\n' \"$*\" >> {log}\n"
                'action="$3"\n'
                "shift 3\n"
                'rule="$*"\n'
                'case "$action" in\n'
                f'  -C) grep -Fxq "$rule" {iptables_state} ;;\n'
                f"  -A) grep -Fxq \"$rule\" {iptables_state} || printf '%s\\\\n' \"$rule\" >> {iptables_state} ;;\n"
                "  -D)\n"
                f'    grep -Fxq "$rule" {iptables_state} || exit 1\n'
                f'    grep -Fxv "$rule" {iptables_state} > {iptables_state}.tmp || true\n'
                f'    mv {iptables_state}.tmp {iptables_state}\n'
                "    ;;\n"
                f"  -S) sed 's/^/-A /' {iptables_state} ;;\n"
                "esac\n"
            )
            netfilter_persistent = bin_dir / "netfilter-persistent"
            netfilter_persistent.write_text(
                "#!/bin/bash\n"
                f"printf 'netfilter-persistent %s\\n' \"$*\" >> {log}\n"
            )
            chown = bin_dir / "chown"
            chown.write_text(
                "#!/bin/bash\n" f"printf 'chown %s\\n' \"$*\" >> {log}\n"
            )
            for tool in (
                ip,
                nft,
                sqlite3,
                iptables,
                netfilter_persistent,
                chown,
            ):
                tool.chmod(0o755)

            pipefail = "-o pipefail" if "bash" in (shell or "") else ""
            script = (
                f"set -eu {pipefail}\n".replace("  ", " ")
                + 'cmd_exists() { command -v "$1" >/dev/null 2>&1; }\n'
                'have() { command -v "$1" >/dev/null 2>&1; }\n'
                # Passthroughs force the plain-sqlite3 path deterministically.
                # The callers use a user that exists on no host, and
                # preremove's real helper would otherwise take the runuser
                # branch on hosts that have a chv user.
                'chv_sqlite() { sqlite3 "$@"; }\n'
                'chv_sqlite_read() { sqlite3 "$@"; }\n'
                f"CHV_DB_PATH='{db}'\n"
                "CHV_USER=chv-no-such-user\n"
                "INSTALL_CHV_BRIDGE_NAME=chvbr0\n"
                "INSTALL_CHV_BRIDGE_CIDR=10.200.0.1/24\n"
                f"CHV_HOST_ETC='{etc}'\n"
                f"CHV_IPTABLES_RULES_V4='{rules}'\n"
                f"{functions}\n"
                "delete_chv_network_state\n"
            )
            subprocess.run(
                [shell, "-c", script],
                env=dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}"),
                check=True,
                capture_output=True,
                text=True,
            )
            calls = log.read_text()
            persisted = rules.read_text()

        self.assertIn("sqlite3", calls, relative)
        self.assertIn("ip netns del ns-dbonly", calls, relative)
        self.assertIn("nft delete table inet chv-dbonly", calls, relative)
        self.assertIn("ip link del dev br-dbonly", calls, relative)
        # `gonecur` has no route and no rule naming its bridge; only the
        # database row can supply the CIDR for the current NAT form.
        self.assertIn("ip netns del ns-gonecur", calls, relative)
        self.assertIn("nft delete table inet chv-gonecur", calls, relative)
        self.assertIn("ip link del dev br-gonecur", calls, relative)
        self.assertIn(
            "iptables -t nat -D POSTROUTING -s 10.205.0.0/24 "
            "! -d 10.205.0.0/24 -j MASQUERADE",
            calls,
            relative,
        )
        # A free-text database cidr is not trusted: the id is still torn
        # down, but the invalid hint never reaches iptables.
        self.assertIn("ip link del dev br-badcidr", calls, relative)
        self.assertIn("nft delete table inet chv-badcidr", calls, relative)
        self.assertNotIn("10.211.0.0/24", calls, relative)
        self.assertFalse(
            pathlib.Path("/tmp/chv-pwned").exists(),
            "a cidr hint must never execute as shell",
        )
        self.assertNotIn("10.205.0.0/24", persisted, relative)
        self.assertIn(
            "-A POSTROUTING -s 10.9.9.0/24 -j MASQUERADE", persisted, relative
        )
        # The baseline bridge has no route either, so the `default` row's
        # CIDR drives the attempted current-form deletion.
        self.assertIn(
            "iptables -t nat -C POSTROUTING -s 10.200.0.0/24 "
            "! -d 10.200.0.0/24 -j MASQUERADE",
            calls,
            relative,
        )
        self.assertIn("netfilter-persistent save", calls, relative)
        # A root sqlite3 open can create root-owned WAL sidecars. Both the
        # id lookup and the new cidr lookup hand them back to the service
        # user (the id lookup runs before any SELECT cidr). The bash copies
        # derive the owner from $CHV_USER; preremove.sh hardcodes `chv`.
        owner = (
            "chv:chv"
            if relative == "packaging/scripts/preremove.sh"
            else "chv-no-such-user:chv-no-such-user"
        )
        self.assertGreaterEqual(calls.count(f"chown {owner}"), 2, relative)
        before_cidr, after_cidr = calls.split("SELECT cidr", 1)
        self.assertIn(f"chown {owner}", before_cidr, relative)
        self.assertIn(f"chown {owner}", after_cidr, relative)

    def _assert_install_baseline_cidr_fallback(self):
        # install.sh writes the baseline NAT rule from INSTALL_CHV_BRIDGE_CIDR.
        # If the database has no `default` row and the bridge is already gone,
        # that value is the only source of the subnet. Cover a /24 and a
        # host-bit-carrying /16, which install.sh writes verbatim.
        source = (ROOT / "scripts/install.sh").read_text()
        functions = "\n".join(
            re.search(rf"^{name}\(\) \{{.*?\n\}}", source, re.S | re.M).group(0)
            for name in (
                "chv_bridge_name_for_network",
                "chv_network_ids",
                "chv_network_cidr",
                "remove_chv_bridge_and_nat",
                "delete_chv_network_state",
            )
        )
        for configured, expected in (
            ("10.206.0.1/24", "10.206.0.0/24"),
            ("10.206.5.1/16", "10.206.5.0/16"),
        ):
            with self.subTest(configured=configured):
                with tempfile.TemporaryDirectory() as tmp:
                    tmp_path = pathlib.Path(tmp)
                    bin_dir = tmp_path / "bin"
                    bin_dir.mkdir()
                    log = tmp_path / "calls.log"
                    log.write_text("")
                    etc = tmp_path / "etc"
                    (etc / "sysctl.d").mkdir(parents=True)
                    rules = tmp_path / "rules.v4"
                    rules.write_text("*nat\nCOMMIT\n")
                    ip = bin_dir / "ip"
                    ip.write_text(
                        "#!/bin/bash\n"
                        f"printf 'ip %s\\n' \"$*\" >> {log}\n"
                        "exit 1\n"
                    )
                    nft = bin_dir / "nft"
                    nft.write_text(
                        "#!/bin/bash\n"
                        f"printf 'nft %s\\n' \"$*\" >> {log}\n"
                    )
                    iptables = bin_dir / "iptables"
                    iptables.write_text(
                        "#!/bin/bash\n"
                        f"printf 'iptables %s\\n' \"$*\" >> {log}\n"
                        'case "$3" in\n'
                        "  -C) exit 1 ;;\n"
                        "  *) exit 0 ;;\n"
                        "esac\n"
                    )
                    # delete_chv_network_state ends with
                    # `netfilter-persistent save`; never let a sandbox run
                    # rewrite the host's persisted iptables rules.
                    netfilter_persistent = bin_dir / "netfilter-persistent"
                    netfilter_persistent.write_text(
                        "#!/bin/bash\n"
                        f"printf 'netfilter-persistent %s\\n' \"$*\" >> {log}\n"
                    )
                    for tool in (ip, nft, iptables, netfilter_persistent):
                        tool.chmod(0o755)
                    script = (
                        "set -euo pipefail\n"
                        'cmd_exists() { command -v "$1" >/dev/null 2>&1; }\n'
                        'have() { command -v "$1" >/dev/null 2>&1; }\n'
                        "CHV_DB_PATH=/nonexistent.db\n"
                        "CHV_USER=chv-no-such-user\n"
                        "INSTALL_CHV_BRIDGE_NAME=chvbr0\n"
                        f"INSTALL_CHV_BRIDGE_CIDR={configured}\n"
                        f"CHV_HOST_ETC='{etc}'\n"
                        f"CHV_IPTABLES_RULES_V4='{rules}'\n"
                        f"{functions}\n"
                        "delete_chv_network_state\n"
                    )
                    subprocess.run(
                        ["bash", "-c", script],
                        env=dict(
                            os.environ,
                            PATH=f"{bin_dir}:{os.environ['PATH']}",
                        ),
                        check=True,
                        capture_output=True,
                        text=True,
                    )
                    calls = log.read_text()
                    # If the sandbox were missing the fake, the host's real
                    # netfilter-persistent would run and leave no log entry.
                    self.assertIn("netfilter-persistent save", calls)
                self.assertIn(
                    f"iptables -t nat -C POSTROUTING -s {expected} "
                    f"! -d {expected} -j MASQUERADE",
                    calls,
                )

    @unittest.skipUnless(shutil.which("bash"), "bash is required")
    def test_network_id_discovery_survives_failing_nft_and_ip(self):
        # A partially failing nft/ip must not truncate id discovery or abort
        # the teardown under bash pipefail. Whatever the tool printed before
        # exiting non-zero is still used.
        for relative in (
            "scripts/install.sh",
            "scripts/quick-install.sh",
            "packaging/scripts/preremove.sh",
        ):
            with self.subTest(script=relative):
                source = (ROOT / relative).read_text()
                functions = re.search(
                    r"^chv_network_ids\(\) \{.*?\n\}", source, re.S | re.M
                ).group(0)
                with tempfile.TemporaryDirectory() as tmp:
                    bin_dir = pathlib.Path(tmp) / "bin"
                    bin_dir.mkdir()
                    nft = bin_dir / "nft"
                    nft.write_text(
                        "#!/bin/bash\n"
                        'if [ "$1 $2" = "list tables" ]; then\n'
                        "  printf '%s\\n' 'table inet chv-deadbeef'\n"
                        "  exit 1\n"
                        "fi\n"
                    )
                    ip = bin_dir / "ip"
                    ip.write_text(
                        "#!/bin/bash\n"
                        'if [ "$1 $2" = "netns list" ]; then\n'
                        "  printf '%s\\n' ns-default\n"
                        "  exit 1\n"
                        "fi\n"
                    )
                    nft.chmod(0o755)
                    # A failing sort must not discard the ids it already
                    # received. Under pipefail it would otherwise abort
                    # preremove's `chv_network_ids | while` teardown.
                    sort_tool = bin_dir / "sort"
                    sort_tool.write_text(
                        "#!/bin/bash\n"
                        "cat\n"
                        "exit 1\n"
                    )
                    ip.chmod(0o755)
                    sort_tool.chmod(0o755)
                    script = (
                        "set -euo pipefail\n"
                        'cmd_exists() { command -v "$1" >/dev/null 2>&1; }\n'
                        'have() { command -v "$1" >/dev/null 2>&1; }\n'
                        "CHV_DB_PATH=/nonexistent.db\n"
                        "CHV_USER=chv-no-such-user\n"
                        f"{functions}\n"
                        "chv_network_ids\n"
                    )
                    result = subprocess.run(
                        ["bash", "-c", script],
                        env=dict(
                            os.environ,
                            PATH=f"{bin_dir}:{os.environ['PATH']}",
                        ),
                        check=True,
                        capture_output=True,
                        text=True,
                    )
                ids = result.stdout.split()
                self.assertIn("deadbeef", ids, relative)
                self.assertIn("default", ids, relative)

    def test_network_sweep_survives_failing_nft(self):
        # The final orphan-table sweep re-lists nft tables. If that listing
        # prints a row and then exits non-zero, pipefail would abort the whole
        # teardown before the table is deleted unless the pipeline is guarded.
        for relative in (
            "scripts/install.sh",
            "scripts/quick-install.sh",
            "packaging/scripts/preremove.sh",
        ):
            with self.subTest(script=relative):
                source = (ROOT / relative).read_text()
                functions = "\n".join(
                    re.search(rf"^{name}\(\) \{{.*?\n\}}", source, re.S | re.M).group(0)
                    for name in (
                        "chv_bridge_name_for_network",
                        "chv_network_ids",
                        "chv_network_cidr",
                        "remove_chv_bridge_and_nat",
                        "delete_chv_network_state",
                    )
                )
                with tempfile.TemporaryDirectory() as tmp:
                    tmp_path = pathlib.Path(tmp)
                    bin_dir = tmp_path / "bin"
                    bin_dir.mkdir()
                    log = tmp_path / "calls.log"
                    log.write_text("")
                    count = tmp_path / "nft-list.count"
                    etc = tmp_path / "etc"
                    (etc / "sysctl.d").mkdir(parents=True)
                    rules = tmp_path / "rules.v4"
                    rules.write_text("*nat\nCOMMIT\n")

                    nft = bin_dir / "nft"
                    nft.write_text(
                        "#!/bin/bash\n"
                        "printf 'nft %s\\n' \"$*\" >> " + str(log) + "\n"
                        'if [ "$1 $2" = "list tables" ]; then\n'
                        "  n=$(cat " + str(count) + " 2>/dev/null || echo 0)\n"
                        "  n=$((n + 1)); printf '%s\\n' \"$n\" > " + str(count) + "\n"
                        # First listing (id discovery) is empty and succeeds;
                        # the sweep listing prints a table and then fails.
                        '  if [ "$n" -ge 2 ]; then\n'
                        "    printf '%s\\n' 'table inet chv-orphan'\n"
                        "    printf '%s\\n' 'table ip filter'\n"
                        "    exit 1\n"
                        "  fi\n"
                        "fi\n"
                        "exit 0\n"
                    )
                    ip = bin_dir / "ip"
                    ip.write_text("#!/bin/bash\nexit 0\n")
                    iptables = bin_dir / "iptables"
                    iptables.write_text(
                        "#!/bin/bash\n"
                        "printf 'iptables %s\\n' \"$*\" >> " + str(log) + "\n"
                        'if [ "$3" = "-C" ]; then exit 1; fi\n'
                        "exit 0\n"
                    )
                    # The sweep runs the full teardown; never let it call
                    # the host's real netfilter-persistent.
                    netfilter_persistent = bin_dir / "netfilter-persistent"
                    netfilter_persistent.write_text(
                        "#!/bin/bash\n"
                        f"printf 'netfilter-persistent %s\\n' \"$*\" >> {log}\n"
                    )
                    for tool in (nft, ip, iptables, netfilter_persistent):
                        tool.chmod(0o755)

                    script = (
                        "set -euo pipefail\n"
                        'cmd_exists() { command -v "$1" >/dev/null 2>&1; }\n'
                        'have() { command -v "$1" >/dev/null 2>&1; }\n'
                        "CHV_DB_PATH=/nonexistent.db\n"
                        "CHV_USER=chv-no-such-user\n"
                        "INSTALL_CHV_BRIDGE_NAME=chvbr0\n"
                        "INSTALL_CHV_BRIDGE_CIDR=10.200.0.1/24\n"
                        f"CHV_HOST_ETC='{etc}'\n"
                        f"CHV_IPTABLES_RULES_V4='{rules}'\n"
                        f"{functions}\n"
                        "delete_chv_network_state\n"
                    )
                    subprocess.run(
                        ["bash", "-c", script],
                        env=dict(
                            os.environ,
                            PATH=f"{bin_dir}:{os.environ['PATH']}",
                        ),
                        check=True,
                        capture_output=True,
                        text=True,
                    )
                    calls = log.read_text()
                self.assertIn(
                    "nft delete table inet chv-orphan", calls, relative
                )
                self.assertIn("netfilter-persistent save", calls, relative)
                # A non-CHV table is never touched.
                self.assertNotIn("nft delete table inet filter", calls, relative)

    def _assert_preremove_upgrade_is_a_noop(self):
        # dpkg/rpm call preremove.sh with `upgrade` (or `1`) on upgrade. The
        # restarted agent adopts live VMs, so no service stop or host teardown
        # may run. Every command that could mutate the host is faked and the
        # env seams point at the sandbox, so a regression cannot touch the
        # test host before this assertion fails.
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            log = tmp_path / "calls.log"
            log.write_text("")
            etc = tmp_path / "etc"
            (etc / "sysctl.d").mkdir(parents=True)
            rules = tmp_path / "rules.v4"
            rules.write_text("*nat\nCOMMIT\n")
            for name in (
                "ip",
                "nft",
                "systemctl",
                "kill",
                "ps",
                "rm",
                "mv",
                "chown",
                "iptables",
                "iptables-save",
                "netfilter-persistent",
                "sqlite3",
                "runuser",
                "sudo",
                "sleep",
                "id",
            ):
                tool = bin_dir / name
                tool.write_text(
                    "#!/bin/bash\n" f"printf '{name} %s\\n' \"$*\" >> {log}\n"
                )
                tool.chmod(0o755)
            env = dict(
                os.environ,
                PATH=f"{bin_dir}:{os.environ['PATH']}",
                CHV_HOST_ETC=str(etc),
                CHV_IPTABLES_RULES_V4=str(rules),
                CHV_DB_PATH=str(tmp_path / "nonexistent.db"),
            )
            for action in ("upgrade", "1"):
                subprocess.run(
                    ["sh", str(ROOT / "packaging/scripts/preremove.sh"), action],
                    env=env,
                    check=True,
                    capture_output=True,
                    text=True,
                )
            self.assertEqual(
                log.read_text(), "", "upgrade must not touch services or host state"
            )

    @unittest.skipUnless(shutil.which("awk"), "awk is required to exercise the matcher")
    def test_vmm_process_matchers_only_select_chv_owned_vmms(self):
        # The match must not signal an unrelated cloud-hypervisor on the host
        # (no CHV api-socket path) nor a shell whose command line merely
        # mentions the path. Run the shipped awk programs against synthetic
        # `ps -eo pid=,comm=,args=` output.
        ps_output = "\n".join(
            (
                "123 cloud-hyperviso /usr/bin/cloud-hypervisor --api-socket /var/lib/chv/agent/vms/aa/vm.sock",
                "124 cloud-hypervisor /opt/other/cloud-hypervisor --api-socket /tmp/x.sock",
                "125 bash bash -c ps -eo pid=,comm=,args= | grep /var/lib/chv/agent/vms/",
                "126 cloud-hyperviso /usr/bin/cloud-hypervisor --api-socket /var/lib/chv/agent/vms-other/bb/vm.sock",
                "127 cloud-hyperviso /usr/bin/cloud-hypervisor --api-socket /var/lib/chv/agent/vms/cc/vm.sock",
            )
        ) + "\n"
        programs = []
        for relative in (
            "scripts/install.sh",
            "scripts/quick-install.sh",
            "packaging/scripts/preremove.sh",
        ):
            text = (ROOT / relative).read_text()
            matches = [
                program
                for program in re.findall(r"awk '([^']*)'", text, re.S)
                if "cloud-hyperviso" in program
            ]
            self.assertTrue(matches, f"{relative}: no VMM matcher")
            programs.extend((relative, program) for program in matches)

        for relative, program in programs:
            result = subprocess.run(
                ["awk", program],
                input=ps_output,
                text=True,
                capture_output=True,
                check=True,
            )
            pids = sorted(line.split()[0] for line in result.stdout.splitlines() if line.strip())
            self.assertEqual(pids, ["123", "127"], f"{relative}: matcher selected {pids}")


    def test_node_join_helper_is_packaged_in_tarball_packages_and_release_workflow(self):
        # #1350: the one-shot enrollment helper must ship everywhere the
        # compute-node role is installed so a fresh host can consume the
        # strict join bundle/token without a repository checkout.
        assemble = (ROOT / "scripts/release/assemble-tarball.sh").read_text()
        self.assertRegex(
            assemble,
            r"for bin in [^\n]*\bchv-node-join\b",
            "tarball assembler must fail closed when chv-node-join is missing",
        )
        self.assertIn(
            'cp target/release/chv-node-join   "${RELEASE_DIR}/bin/"',
            assemble,
        )

        nfpm = (ROOT / "packaging/nfpm/chv-node.yaml").read_text()
        self.assertIn(
            "  - src: target/release/chv-node-join\n    dst: /usr/bin/chv-node-join\n",
            nfpm,
        )
        for relative in (
            "scripts/package/smoke-common.sh",
            "scripts/package/lifecycle-common.sh",
        ):
            text = (ROOT / relative).read_text()
            install_loop = re.search(
                r"for bin in ([^;]+); do", text, re.S
            )
            self.assertIsNotNone(install_loop, relative)
            self.assertIn("chv-node-join", install_loop.group(1))
            self.assertIn(
                '"/usr/bin/${bin}"',
                text,
                f"{relative} must verify the installed helper binary",
            )
            for loop in re.findall(r"for bin in ([^;]+); do", text, re.S):
                if "chvctl" in loop:
                    self.assertIn(
                        "chv-node-join",
                        loop,
                        f"{relative} install/remove binary loops must include chv-node-join",
                    )

        release = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertGreaterEqual(
            release.count("target/release/chv-node-join"),
            2,
            "release workflow must upload and download the helper artifact",
        )

        quick = (ROOT / "scripts/quick-install.sh").read_text()
        self.assertIn(
            'if [ -f "${extract_dir}/bin/chv-node-join" ]; then',
            quick,
        )
        self.assertIn(
            'install -m 0755 "${extract_dir}/bin/chv-node-join" /usr/bin/',
            quick,
        )
        self.assertIn("/usr/bin/chv-node-join", quick.split("uninstall()", 1)[1])

        installer = (ROOT / "scripts/install.sh").read_text()
        all_in_one = re.search(
            r"^install_binaries_and_assets\(\) \{(.*?)^\}", installer, re.S | re.M
        )
        self.assertIsNotNone(all_in_one)
        self.assertIn("chv-node-join", all_in_one.group(1))
        role_node = re.search(
            r"^install_role_binaries\(\) \{(.*?)^\}", installer, re.S | re.M
        )
        self.assertIsNotNone(role_node)
        self.assertIn(
            'fatal "release tarball is missing bin/chv-node-join, required for node join"',
            role_node.group(1),
        )
        subprocess.run(["bash", "-n", str(ROOT / "scripts/install.sh")], check=True)
        subprocess.run(
            ["bash", "-n", str(ROOT / "scripts/quick-install.sh")], check=True
        )
        subprocess.run(
            ["bash", "-n", str(ROOT / "scripts/release/assemble-tarball.sh")],
            check=True,
        )

    def test_node_package_declares_runtime_tools_without_widening_the_agent_root(self):
        # The node package's external tools are not extras: agent/nwd/stord
        # invoke them on the VM-create path. genisoimage and wireguard-tools
        # are EPEL-only on EL, so rpm must keep them soft; deb can be hard.
        nfpm = (ROOT / "packaging/nfpm/chv-node.yaml").read_text()
        deb = nfpm.split("  deb:", 1)[1].split("  rpm:", 1)[0]
        rpm = nfpm.split("  rpm:", 1)[1].split("contents:", 1)[0]
        for tool in ("dnsmasq-base", "genisoimage", "qemu-utils"):
            self.assertIn(f"      - {tool}\n", deb, f"deb must depend on {tool}")
        for tool in ("dnsmasq", "qemu-img"):
            self.assertIn(f"      - {tool}\n", rpm, f"rpm must depend on {tool}")
        self.assertNotIn("      - genisoimage\n", rpm.split("    recommends:", 1)[0])
        self.assertIn("      - genisoimage\n", rpm.split("    recommends:", 1)[1])
        self.assertIn("      - wireguard-tools\n", rpm.split("    recommends:", 1)[1])

        # stord's API-boundary allowlist must expose only the directory it
        # materializes VM disks in, not the agent root that also holds
        # identity private keys and the core DB. Check the exact field
        # lines (not a bare substring): install surfaces carry two
        # allowlists (agent pass-through + stord config), and a regression
        # in either one must fail.
        surfaces = {
            "docs/examples/agent.toml": {"stord_path_allowlist": 1},
            "docs/examples/stord.toml": {"path_allowlist": 1},
            # install.sh carries the all-in-one template, the multi-host
            # role template, and the online join role template; all agent
            # pass-throughs and all stord configs must stay confined to the
            # same disk roots.
            "scripts/install.sh": {
                "stord_path_allowlist": 3,
                "path_allowlist": 3,
            },
            "scripts/quick-install.sh": {
                "stord_path_allowlist": 1,
                "path_allowlist": 1,
            },
            "packaging/container/webui-smoke-entrypoint.sh": {
                "stord_path_allowlist": 1,
                "path_allowlist": 1,
            },
            "scripts/integration/qual/deploy.sh": {
                "stord_path_allowlist": 1,
                "path_allowlist": 1,
            },
        }
        for relative, fields in surfaces.items():
            lines = (ROOT / relative).read_text().splitlines()
            blocks = []
            for field, expected in fields.items():
                starts = [
                    index for index, line in enumerate(lines) if line.startswith(field + " =")
                ]
                self.assertEqual(
                    len(starts),
                    expected,
                    f"{relative}: expected {expected} {field} field(s)",
                )
                for index in starts:
                    block = lines[index]
                    if block.rstrip().endswith("["):
                        cursor = index + 1
                        while cursor < len(lines) and not lines[cursor].strip().startswith("]"):
                            block += "\n" + lines[cursor]
                            cursor += 1
                    blocks.append(block)
                    self.assertTrue(
                        "agent/vms" in block or "${agent_dir}/vms" in block,
                        f"{relative}: {field} must include the agent vms dir",
                    )
            # Parse every quoted element so a regression that inserts the
            # agent root anywhere in the array fails, not only at the ends.
            forbidden = {
                "/var/lib/chv/agent",
                "${CHV_DATA_DIR}/agent",
                "${agent_dir}",
            }
            for block in blocks:
                for value in re.findall(r'"([^"]*)"', block):
                    self.assertNotIn(
                        value.rstrip("/"),
                        forbidden,
                        f"{relative}: allowlist must not expose the agent root",
                    )

        # The postinstall must check the VMM where the agent config points,
        # and the rpm smoke/lifecycle lanes must install hard deps before
        # `rpm -i`/`rpm -ivh` (which cannot fetch them).
        postinstall = (ROOT / "packaging/scripts/postinstall.sh").read_text()
        self.assertIn("[ ! -x /usr/bin/cloud-hypervisor ]", postinstall)
        smoke = (ROOT / "scripts/package/smoke-rpm.sh").read_text()
        self.assertLess(
            smoke.index("dnf install -y dnsmasq qemu-img"),
            smoke.index("rpm -ivh /packages/"),
            "the rpm smoke must preinstall the hard dependencies",
        )
        lifecycle = (ROOT / "scripts/package/lifecycle-rpm.sh").read_text()
        self.assertLess(
            lifecycle.index("dnf install -y dnsmasq qemu-img"),
            lifecycle.index("rpm -i /packages/new/"),
            "the rpm lifecycle lane must preinstall the hard dependencies",
        )
        kvm_smoke = (ROOT / "scripts/integration/kvm-smoke.sh").read_text()
        self.assertLess(
            kvm_smoke.index("dnf install -y -q dnsmasq qemu-img"),
            kvm_smoke.index('rpm -i "$PACKAGE_DIR"/chv-controlplane-'),
            "the KVM smoke rpm branch must preinstall the hard dependencies",
        )
        # Generated release/nightly/PR install snippets must resolve the node
        # runtime deps too; `rpm -i` cannot. Pin the exact uncontinued lines
        # so a reintroduced backslash-continued heredoc snippet fails loudly.
        for relative, lines in (
            (
                ".github/workflows/release.yml",
                (
                    "sudo dnf install -y ./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm",
                    "sudo dnf install -y ./chv-node-${ASSET_VERSION}-1.x86_64.rpm",
                    "sudo dnf install -y ./chvctl-${ASSET_VERSION}-1.x86_64.rpm",
                ),
            ),
            (
                ".github/workflows/package-nightly.yml",
                (
                    "sudo dnf install -y ./chv-controlplane-${ASSET_VERSION_RPM}-1.x86_64.rpm",
                    "sudo dnf install -y ./chv-node-${ASSET_VERSION_RPM}-1.x86_64.rpm",
                    "sudo dnf install -y ./chvctl-${ASSET_VERSION_RPM}-1.x86_64.rpm",
                ),
            ),
            (
                ".github/workflows/package-pr.yml",
                (
                    "sudo dnf install -y ./chv-controlplane-*.rpm ./chv-node-*.rpm ./chvctl-*.rpm",
                ),
            ),
        ):
            workflow = (ROOT / relative).read_text()
            self.assertNotIn("rpm -i", workflow, f"{relative}: must not publish rpm -i")
            for line in lines:
                self.assertIn(line, workflow, f"{relative}: missing {line!r}")

        # The packaged agent.toml is generated verbatim from this example,
        # and `load_agent_config` (Rust) has a matching drift test: these
        # keys must be top-level, not silently nested under [security].
        import tomllib

        agent = tomllib.loads((ROOT / "docs/examples/agent.toml").read_text())
        self.assertEqual(
            agent.get("stord_path_allowlist"),
            ["/var/lib/chv/storage", "/var/lib/chv/agent/vms"],
        )
        self.assertEqual(agent.get("stord_config_path"), "/etc/chv/stord.toml")
        self.assertEqual(agent.get("nwd_config_path"), "/etc/chv/nwd.toml")
        self.assertNotIn("stord_path_allowlist", agent.get("security", {}))


if __name__ == "__main__":
    unittest.main()
