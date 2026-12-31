//! Read-only probe of Linux kernel 8021q VLAN link support (#1398).
//!
//! Inventory advertisement and nwd's pre-staging refusal share this probe so a
//! host whose kernel cannot create `ip link add ... type vlan` links never
//! advertises `vlan-access` and never partially realizes a tagged topology.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Exact module filenames accepted for `8021q`. `.ko.sign` and other
/// non-loadable sidecar files are deliberately rejected.
const VLAN_MODULE_FILENAMES: &[&str] = &[
    "8021q.ko",
    "8021q.ko.gz",
    "8021q.ko.xz",
    "8021q.ko.zst",
    "8021q.ko.bz2",
    "8021q.ko.lz4",
];

/// Loadable kernel-module filename suffixes (uncompressed and the compressed
/// forms depmod installs). Used for `modules.dep` dependency entries.
const MODULE_FILENAME_SUFFIXES: &[&str] =
    &[".ko", ".ko.gz", ".ko.xz", ".ko.zst", ".ko.bz2", ".ko.lz4"];

const VLAN_MODULE_NAME: &str = "8021q";
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// Read-only, fail-closed probe of Linux kernel 8021q VLAN link support.
///
/// Positive proofs, covering both built-in and modular kernels without mutating
/// the host:
/// - `/sys/module/8021q` exists (loaded module or built-in module registered in
///   sysfs) or `/proc/net/vlan` exists (8021q initialized its per-net proc
///   entry, which is also true for built-in support);
/// - the running kernel's config proves `CONFIG_VLAN_8021Q=y` (built-in),
///   including gzip-compressed `/proc/config.gz`;
/// - the running kernel's module metadata proves `8021q` is built in
///   (`modules.builtin`), or installed and actually loadable via module
///   autoload:
///   - `modules.alias` maps `rtnl-link-vlan` to `8021q`;
///   - `modules.dep` has an `8021q.ko*` entry whose module file and complete
///     dependency closure exist, are confined under the module root (no
///     absolute paths, traversal, or symlink escape), and use loadable module
///     filenames (never `.sign`);
///   - `/proc/cmdline` has no `module_blacklist=` entry naming `8021q`;
///   - no modprobe config (`/etc/modprobe.conf`, `/etc/modprobe.d`,
///     `/run/modprobe.d`, `/usr/lib/modprobe.d`,
///     `/usr/local/lib/modprobe.d`, `/lib/modprobe.d`) blacklists `8021q` or
///     overrides its `install` command (all install overrides fail closed).
///
/// `CONFIG_VLAN_8021Q=m` alone is deliberately not proof: a host whose module
/// files were removed (the #1398 node3 failure) still carries that config line
/// while `ip link add ... type vlan` fails with "Unknown device type". The
/// probe never guesses from a directory scan when module metadata is absent or
/// stale; if none of the facts above can be read, it fails closed and reports
/// no support.
///
/// Container note: this probes the paths visible in the caller's mount
/// namespace. A containerized agent/nwd must expose the host's matching
/// `/lib/modules` (or `/boot` config) to prove modular support; otherwise a
/// modular 8021q host fails closed and withholds VLAN capabilities.
pub fn probe_vlan_8021q_support() -> bool {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|release| release.trim().to_string())
        .filter(|release| !release.is_empty() && !release.contains('/') && !release.contains(".."));
    let mut config_paths = vec![PathBuf::from("/proc/config.gz")];
    if let Some(release) = release.as_deref() {
        config_paths.push(PathBuf::from(format!("/boot/config-{release}")));
        for root in ["/lib/modules", "/usr/lib/modules"] {
            let base = PathBuf::from(root).join(release);
            config_paths.push(base.join("config"));
            config_paths.push(base.join("build/.config"));
        }
    }
    probe_vlan_8021q_support_from_paths(
        Path::new("/sys/module/8021q"),
        Path::new("/proc/net/vlan"),
        &config_paths,
        &[
            PathBuf::from("/lib/modules"),
            PathBuf::from("/usr/lib/modules"),
        ],
        &[
            PathBuf::from("/etc/modprobe.conf"),
            PathBuf::from("/etc/modprobe.d"),
            PathBuf::from("/run/modprobe.d"),
            PathBuf::from("/usr/lib/modprobe.d"),
            PathBuf::from("/usr/local/lib/modprobe.d"),
            PathBuf::from("/lib/modprobe.d"),
        ],
        Path::new("/proc/cmdline"),
        release.as_deref(),
    )
}

fn vlan_module_filename_matches(name: &str) -> bool {
    VLAN_MODULE_FILENAMES.contains(&name)
}

fn kernel_module_filename_matches(name: &str) -> bool {
    MODULE_FILENAME_SUFFIXES
        .iter()
        .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

fn kernel_config_proves_builtin_vlan(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let content = if bytes.starts_with(&[0x1f, 0x8b]) {
        let decoder = flate2::read::GzDecoder::new(&bytes[..]);
        let mut limited = decoder.take(MAX_CONFIG_BYTES.saturating_add(1));
        let mut decompressed = Vec::new();
        if limited.read_to_end(&mut decompressed).is_err()
            || decompressed.len() as u64 > MAX_CONFIG_BYTES
        {
            return false;
        }
        String::from_utf8_lossy(&decompressed).into_owned()
    } else if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return false;
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    content
        .lines()
        .any(|line| line.trim() == "CONFIG_VLAN_8021Q=y")
}

fn modules_builtin_lists_vlan(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    content.lines().any(|raw| {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            return false;
        }
        let path = Path::new(line);
        if path.is_absolute()
            || !path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return false;
        }
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(vlan_module_filename_matches)
    })
}

fn modules_alias_proves_vlan_autoload(modules_root: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(modules_root.join("modules.alias")) else {
        return false;
    };
    content.lines().any(|raw| {
        let line = raw.split('#').next().unwrap_or("").trim();
        let mut tokens = line.split_whitespace();
        matches!(
            (tokens.next(), tokens.next(), tokens.next()),
            (
                Some("alias"),
                Some("rtnl-link-vlan"),
                Some(module)
            ) if module == VLAN_MODULE_NAME
        )
    })
}

fn cmdline_blacklists_module(cmdline_path: &Path, module: &str) -> bool {
    let Ok(content) = std::fs::read_to_string(cmdline_path) else {
        return false;
    };
    content.split_whitespace().any(|token| {
        token
            .strip_prefix("module_blacklist=")
            .is_some_and(|entries| entries.split(',').any(|entry| entry.trim() == module))
    })
}

fn modprobe_line_blocks_module(raw: &str, module: &str) -> bool {
    let line = raw.split('#').next().unwrap_or("").trim();
    let mut tokens = line.split_whitespace();
    match (tokens.next(), tokens.next()) {
        (Some("blacklist"), Some(name)) if name == module => true,
        // Any install override for 8021q is treated as fail-closed: only a
        // real module load proves support and arbitrary shell commands cannot
        // be verified read-only.
        (Some("install"), Some(name)) if name == module => true,
        _ => false,
    }
}

fn module_is_blacklisted(modprobe_paths: &[PathBuf], cmdline_path: &Path, module: &str) -> bool {
    if cmdline_blacklists_module(cmdline_path, module) {
        return true;
    }
    for path in modprobe_paths {
        if path.is_file() {
            let Ok(content) = std::fs::read_to_string(path) else {
                continue;
            };
            if content
                .lines()
                .any(|raw| modprobe_line_blocks_module(raw, module))
            {
                return true;
            }
        } else if path.is_dir() {
            let Ok(entries) = std::fs::read_dir(path) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("conf"))
                .collect();
            files.sort();
            for file in files {
                let Ok(content) = std::fs::read_to_string(&file) else {
                    continue;
                };
                if content
                    .lines()
                    .any(|raw| modprobe_line_blocks_module(raw, module))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Resolve a `modules.dep` path strictly under `modules_root`: reject
/// absolute paths and any non-`Normal` component (`..`, `.`, root), then
/// canonicalize both sides so a symlink cannot escape the module tree.
fn confined_module_path(modules_root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = relative.trim();
    if relative.is_empty() {
        return None;
    }
    let relative_path = Path::new(relative);
    if relative_path.is_absolute()
        || !relative_path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let canonical_root = std::fs::canonicalize(modules_root).ok()?;
    let canonical = std::fs::canonicalize(modules_root.join(relative_path)).ok()?;
    if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
        return None;
    }
    Some(canonical)
}

fn modules_dep_has_loadable_vlan_module(
    modules_root: &Path,
    modprobe_paths: &[PathBuf],
    cmdline_path: &Path,
) -> bool {
    if module_is_blacklisted(modprobe_paths, cmdline_path, VLAN_MODULE_NAME)
        || !modules_alias_proves_vlan_autoload(modules_root)
    {
        return false;
    }
    let Ok(content) = std::fs::read_to_string(modules_root.join("modules.dep")) else {
        return false;
    };
    let mut dependency_map: std::collections::HashMap<&str, Vec<&str>> =
        std::collections::HashMap::new();
    for line in content.lines() {
        if let Some((module_path, dependencies)) = line.split_once(':') {
            dependency_map.insert(
                module_path.trim(),
                dependencies.split_whitespace().collect(),
            );
        }
    }
    fn closure_is_loadable(
        modules_root: &Path,
        dependency_map: &std::collections::HashMap<&str, Vec<&str>>,
        path: &str,
        visited: &mut std::collections::HashSet<String>,
    ) -> bool {
        let Some(filename) = Path::new(path).file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        if !kernel_module_filename_matches(filename)
            || confined_module_path(modules_root, path).is_none()
        {
            return false;
        }
        if !visited.insert(path.to_string()) {
            // A dependency cycle cannot make a missing file loadable; treat a
            // repeated node as already verified for this traversal.
            return true;
        }
        let Some(dependencies) = dependency_map.get(path) else {
            // Every node in the dependency closure must have its own explicit
            // modules.dep entry (even leaves end with `:`); a present module
            // file with no metadata entry is not proof of loadability.
            return false;
        };
        dependencies.iter().all(|dependency| {
            closure_is_loadable(modules_root, dependency_map, dependency, visited)
        })
    }
    for module_path in dependency_map.keys() {
        let Some(filename) = Path::new(*module_path)
            .file_name()
            .and_then(|name| name.to_str())
        else {
            continue;
        };
        if !vlan_module_filename_matches(filename)
            || confined_module_path(modules_root, module_path).is_none()
        {
            continue;
        }
        let mut visited = std::collections::HashSet::new();
        if closure_is_loadable(modules_root, &dependency_map, module_path, &mut visited) {
            return true;
        }
    }
    false
}

fn probe_vlan_8021q_support_from_paths(
    sys_module_path: &Path,
    proc_vlan_path: &Path,
    config_paths: &[PathBuf],
    module_roots: &[PathBuf],
    modprobe_paths: &[PathBuf],
    cmdline_path: &Path,
    kernel_release: Option<&str>,
) -> bool {
    if sys_module_path.exists() || proc_vlan_path.exists() {
        return true;
    }
    if config_paths
        .iter()
        .any(|path| kernel_config_proves_builtin_vlan(path))
    {
        return true;
    }
    let Some(release) = kernel_release
        .map(str::trim)
        .filter(|release| !release.is_empty() && !release.contains('/') && !release.contains(".."))
    else {
        return false;
    };
    module_roots.iter().any(|root| {
        let base = root.join(release);
        modules_builtin_lists_vlan(&base.join("modules.builtin"))
            || modules_dep_has_loadable_vlan_module(&base, modprobe_paths, cmdline_path)
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    /// Create a loadable module tree + alias + dependency closure for `8021q`.
    fn installable_tree(base: &Path, release: &str) -> (PathBuf, PathBuf) {
        let release_dir = base.join(release);
        write_file(
            &release_dir.join("modules.alias"),
            b"alias rtnl-link-vlan 8021q\n",
        );
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.zst kernel/net/llc/llc.ko.zst\n\
              kernel/net/802/garp.ko.zst:\n\
              kernel/net/llc/llc.ko.zst:\n",
        );
        write_file(&release_dir.join("kernel/net/8021q/8021q.ko.zst"), b"vlan");
        write_file(&release_dir.join("kernel/net/802/garp.ko.zst"), b"garp");
        write_file(&release_dir.join("kernel/net/llc/llc.ko.zst"), b"llc");
        (base.to_path_buf(), release_dir)
    }

    #[test]
    fn probe_detects_loaded_builtin_and_installable_8021q() {
        let base = tempfile::tempdir().unwrap();
        let sys_module = base.path().join("sys-module-8021q");
        let proc_vlan = base.path().join("proc-net-vlan");
        let no_configs: Vec<PathBuf> = Vec::new();
        let no_roots: Vec<PathBuf> = Vec::new();
        let no_modprobe: Vec<PathBuf> = Vec::new();
        let cmdline = base.path().join("proc-cmdline");

        // Nothing provable: fail closed.
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));

        // Loaded module or initialized built-in support exposes sysfs/proc.
        std::fs::create_dir_all(&sys_module).unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));
        std::fs::remove_dir(&sys_module).unwrap();
        std::fs::create_dir_all(&proc_vlan).unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));
        std::fs::remove_dir(&proc_vlan).unwrap();

        // Config =y proves built-in support; =m alone does not (the module
        // file could be missing as on the #1398 host).
        let builtin_config = base.path().join("config-y");
        std::fs::write(&builtin_config, "CONFIG_VLAN_8021Q=y\n").unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&builtin_config),
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));
        let module_config = base.path().join("config-m");
        std::fs::write(&module_config, "CONFIG_VLAN_8021Q=m\n").unwrap();
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&module_config),
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));

        // modules.builtin proves built-in support; only a real 8021q.ko*
        // filename counts (a .sign sidecar is not loadable support).
        let release = "6.8.0-test";
        let module_root = base.path().join("lib-modules");
        let release_dir = module_root.join(release);
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::write(
            release_dir.join("modules.builtin"),
            "kernel/net/8021q/8021q.ko.sign\n",
        )
        .unwrap();
        let roots = vec![module_root.clone()];
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            &no_modprobe,
            &cmdline,
            Some(release),
        ));
        std::fs::write(
            release_dir.join("modules.builtin"),
            "kernel/net/8021q/8021q.ko\n",
        )
        .unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            &no_modprobe,
            &cmdline,
            Some(release),
        ));
        std::fs::remove_file(release_dir.join("modules.builtin")).unwrap();

        // A modular kernel is supported only when modules.alias maps the
        // rtnl-link-vlan kind to 8021q and every module/dependency file is
        // really present for autoloading.
        let (install_root, _) = installable_tree(&base.path().join("installable"), release);
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            std::slice::from_ref(&install_root),
            &no_modprobe,
            &cmdline,
            Some(release),
        ));

        // A malformed kernel release or missing metadata never causes a panic
        // and never falsely proves support.
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            &no_modprobe,
            &cmdline,
            Some("../escape"),
        ));
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            &no_modprobe,
            &cmdline,
            None,
        ));
    }

    #[test]
    fn probe_supports_gzip_proc_config_builtin_vlan() {
        let base = tempfile::tempdir().unwrap();
        let sys_module = base.path().join("sys-module-8021q");
        let proc_vlan = base.path().join("proc-net-vlan");
        let no_roots: Vec<PathBuf> = Vec::new();
        let no_modprobe: Vec<PathBuf> = Vec::new();
        let cmdline = base.path().join("proc-cmdline");

        let config_gz = base.path().join("config.gz");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"CONFIG_VLAN_8021Q=y\n").unwrap();
        write_file(&config_gz, &encoder.finish().unwrap());
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&config_gz),
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"CONFIG_VLAN_8021Q=m\n").unwrap();
        write_file(&config_gz, &encoder.finish().unwrap());
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&config_gz),
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));

        // Over MAX_CONFIG_BYTES must fail closed even if the built-in line
        // appears near the beginning and gzip compression makes the file tiny.
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"CONFIG_VLAN_8021Q=y\n").unwrap();
        encoder
            .write_all(&vec![b'#'; MAX_CONFIG_BYTES as usize])
            .unwrap();
        write_file(&config_gz, &encoder.finish().unwrap());
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&config_gz),
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));

        // Plain configs over the same hard limit fail closed identically.
        let config_plain = base.path().join("config-plain-oversize");
        let mut plain = b"CONFIG_VLAN_8021Q=y\n".to_vec();
        plain.resize(MAX_CONFIG_BYTES as usize + 1, b'#');
        write_file(&config_plain, &plain);
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&config_plain),
            &no_roots,
            &no_modprobe,
            &cmdline,
            Some("6.8.0-test"),
        ));
    }

    #[test]
    fn probe_requires_alias_and_complete_dependency_closure_and_rejects_non_modules() {
        let base = tempfile::tempdir().unwrap();
        let sys_module = base.path().join("sys-module-8021q");
        let proc_vlan = base.path().join("proc-net-vlan");
        let no_configs: Vec<PathBuf> = Vec::new();
        let no_modprobe: Vec<PathBuf> = Vec::new();
        let cmdline = base.path().join("proc-cmdline");
        let release = "6.8.0-test";
        let module_root = base.path().join("lib-modules");
        let release_dir = module_root.join(release);
        let roots = vec![module_root.clone()];
        let probe = |roots: &[PathBuf]| {
            probe_vlan_8021q_support_from_paths(
                &sys_module,
                &proc_vlan,
                &no_configs,
                roots,
                &no_modprobe,
                &cmdline,
                Some(release),
            )
        };

        // Module and alias present but a dependency (garp) missing: not
        // autoloadable, so fail closed.
        write_file(
            &release_dir.join("modules.alias"),
            b"alias rtnl-link-vlan 8021q\n",
        );
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.zst\n",
        );
        write_file(&release_dir.join("kernel/net/8021q/8021q.ko.zst"), b"vlan");
        assert!(!probe(&roots));
        write_file(&release_dir.join("kernel/net/802/garp.ko.zst"), b"garp");
        // A present dependency file with no explicit modules.dep entry is not
        // a verified leaf in the closure.
        assert!(!probe(&roots));
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.zst\n\
              kernel/net/802/garp.ko.zst:\n",
        );
        assert!(probe(&roots));

        // Full closure: a transitive dependency listed for garp must also be
        // present, not just the direct dependency named on the 8021q line.
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.zst\n\
              kernel/net/802/garp.ko.zst: kernel/net/802/mrp.ko.zst\n\
              kernel/net/802/mrp.ko.zst:\n",
        );
        assert!(!probe(&roots));
        write_file(&release_dir.join("kernel/net/802/mrp.ko.zst"), b"mrp");
        assert!(probe(&roots));

        // A dependency sidecar named `.ko.sign` is not a loadable module.
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.sign\n",
        );
        write_file(
            &release_dir.join("kernel/net/802/garp.ko.sign"),
            b"signature",
        );
        assert!(!probe(&roots));
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.zst\n\
              kernel/net/802/garp.ko.zst:\n",
        );

        // modules.alias must explicitly map the rtnl-link-vlan kind.
        write_file(
            &release_dir.join("modules.alias"),
            b"alias other-link 8021q\n",
        );
        assert!(!probe(&roots));
        write_file(
            &release_dir.join("modules.alias"),
            b"alias rtnl-link-vlan 8021q\n",
        );

        // `.sign` and unknown suffixes are not loadable modules even when
        // the files exist.
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.sign:\n",
        );
        write_file(&release_dir.join("kernel/net/8021q/8021q.ko.sign"), b"sig");
        assert!(!probe(&roots));
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.disabled:\n",
        );
        write_file(
            &release_dir.join("kernel/net/8021q/8021q.ko.disabled"),
            b"disabled",
        );
        assert!(!probe(&roots));

        // Metadata absent/stale is not rescued by a directory scan: the file
        // in the standard location alone does not prove support.
        std::fs::remove_file(release_dir.join("modules.dep")).unwrap();
        std::fs::remove_file(release_dir.join("modules.alias")).unwrap();
        write_file(&release_dir.join("kernel/net/8021q/8021q.ko.zst"), b"vlan");
        assert!(!probe(&roots));

        // Stale modules.dep naming a missing module is not rescued by a file
        // sitting in the standard directory.
        write_file(
            &release_dir.join("modules.alias"),
            b"alias rtnl-link-vlan 8021q\n",
        );
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst:\n",
        );
        std::fs::remove_file(release_dir.join("kernel/net/8021q/8021q.ko.zst")).unwrap();
        write_file(
            &release_dir.join("kernel/net/8021q/8021q.ko"),
            b"standard-location",
        );
        assert!(!probe(&roots));
    }

    #[test]
    fn probe_rejects_unconfined_module_paths_and_symlink_escape() {
        let base = tempfile::tempdir().unwrap();
        let sys_module = base.path().join("sys-module-8021q");
        let proc_vlan = base.path().join("proc-net-vlan");
        let no_configs: Vec<PathBuf> = Vec::new();
        let no_modprobe: Vec<PathBuf> = Vec::new();
        let cmdline = base.path().join("proc-cmdline");
        let release = "6.8.0-test";
        let module_root = base.path().join("lib-modules");
        let release_dir = module_root.join(release);
        let outside = base.path().join("outside");
        let roots = vec![module_root.clone()];
        let probe = || {
            probe_vlan_8021q_support_from_paths(
                &sys_module,
                &proc_vlan,
                &no_configs,
                &roots,
                &no_modprobe,
                &cmdline,
                Some(release),
            )
        };
        write_file(
            &release_dir.join("modules.alias"),
            b"alias rtnl-link-vlan 8021q\n",
        );
        write_file(&outside.join("8021q.ko.zst"), b"outside");
        write_file(&outside.join("garp.ko.zst"), b"outside-dep");

        // Relative traversal out of the module root.
        write_file(
            &release_dir.join("modules.dep"),
            b"../../outside/8021q.ko.zst:\n",
        );
        assert!(!probe());

        // Absolute path outside the module root.
        write_file(
            &release_dir.join("modules.dep"),
            format!("{}:\n", outside.join("8021q.ko.zst").display()).as_bytes(),
        );
        assert!(!probe());

        // Symlinked module file escaping the module root.
        let module_link = release_dir.join("kernel/net/8021q/8021q.ko.zst");
        std::fs::create_dir_all(module_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.join("8021q.ko.zst"), &module_link).unwrap();
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst:\n",
        );
        assert!(!probe());

        // Real module plus a dependency symlink escaping the root.
        std::fs::remove_file(&module_link).unwrap();
        write_file(&module_link, b"module");
        let dep_link = release_dir.join("kernel/net/802/garp.ko.zst");
        std::fs::create_dir_all(dep_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.join("garp.ko.zst"), &dep_link).unwrap();
        write_file(
            &release_dir.join("modules.dep"),
            b"kernel/net/8021q/8021q.ko.zst: kernel/net/802/garp.ko.zst\n\
              kernel/net/802/garp.ko.zst:\n",
        );
        assert!(!probe());

        // Confined module and dependency: proven.
        std::fs::remove_file(&dep_link).unwrap();
        write_file(&dep_link, b"dependency");
        assert!(probe());
    }

    #[test]
    fn probe_rejects_cmdline_and_all_modprobe_blocks_and_install_overrides() {
        let base = tempfile::tempdir().unwrap();
        let sys_module = base.path().join("sys-module-8021q");
        let proc_vlan = base.path().join("proc-net-vlan");
        let no_configs: Vec<PathBuf> = Vec::new();
        let release = "6.8.0-test";
        let (module_root, _) = installable_tree(&base.path().join("lib-modules"), release);
        let modprobe_dir = base.path().join("modprobe.d");
        let modprobe_conf = base.path().join("etc-modprobe.conf");
        let local_modprobe_dir = base.path().join("usr-local-lib-modprobe.d");
        let cmdline = base.path().join("proc-cmdline");
        let roots = vec![module_root];
        let modprobe_paths = vec![
            modprobe_conf.clone(),
            modprobe_dir.clone(),
            local_modprobe_dir.clone(),
        ];
        let probe = || {
            probe_vlan_8021q_support_from_paths(
                &sys_module,
                &proc_vlan,
                &no_configs,
                &roots,
                &modprobe_paths,
                &cmdline,
                Some(release),
            )
        };
        assert!(probe());

        // /etc/modprobe.d style directory.
        write_file(&modprobe_dir.join("blacklist.conf"), b"blacklist 8021q\n");
        assert!(!probe());
        write_file(
            &modprobe_dir.join("blacklist.conf"),
            b"# blacklist 8021q is only a comment\n",
        );
        assert!(probe());
        write_file(
            &modprobe_dir.join("blacklist.conf"),
            b"install 8021q /bin/false\n",
        );
        assert!(!probe());
        write_file(
            &modprobe_dir.join("blacklist.conf"),
            b"install 8021q /bin/true\n",
        );
        assert!(!probe());
        // Even a real-looking module-load override is rejected fail-closed.
        write_file(
            &modprobe_dir.join("blacklist.conf"),
            b"install 8021q /sbin/modprobe --ignore-install 8021q\n",
        );
        assert!(!probe());
        write_file(
            &modprobe_dir.join("blacklist.conf"),
            b"# restore unblocked directory\n",
        );
        assert!(probe());

        // Explicit /etc/modprobe.conf file.
        write_file(&modprobe_conf, b"blacklist 8021q\n");
        assert!(!probe());
        write_file(&modprobe_conf, b"# install 8021q /bin/false\n");
        assert!(probe());
        write_file(
            &modprobe_conf,
            b"install 8021q /sbin/modprobe --ignore-install 8021q\n",
        );
        assert!(!probe());
        write_file(&modprobe_conf, b"options 8021q unused=1\n");
        assert!(probe());

        // /usr/local/lib/modprobe.d style extra source.
        write_file(
            &local_modprobe_dir.join("local-blacklist.conf"),
            b"blacklist 8021q\n",
        );
        assert!(!probe());
        write_file(
            &local_modprobe_dir.join("local-blacklist.conf"),
            b"# unblocked\n",
        );
        assert!(probe());

        // Kernel command-line module_blacklist parses comma-separated entries.
        write_file(
            &cmdline,
            b"console=ttyS0 module_blacklist=foo,8021q quiet\n",
        );
        assert!(!probe());
        write_file(
            &cmdline,
            b"console=ttyS0 module_blacklist=foo,8021q_extra\n",
        );
        assert!(probe());
    }
}
