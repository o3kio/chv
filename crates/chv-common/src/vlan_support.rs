//! Read-only probe of Linux kernel 8021q VLAN link support (#1398).
//!
//! Inventory advertisement and nwd's pre-staging refusal share this probe so a
//! host whose kernel cannot create `ip link add ... type vlan` links never
//! advertises `vlan-access` and never partially realizes a tagged topology.

use std::path::{Path, PathBuf};

/// Read-only, fail-closed probe of Linux kernel 8021q VLAN link support.
///
/// Positive proofs, covering both built-in and modular kernels without mutating
/// the host:
/// - `/sys/module/8021q` exists (loaded module or built-in module registered in
///   sysfs) or `/proc/net/vlan` exists (8021q initialized its per-net proc
///   entry, which is also true for built-in support);
/// - the running kernel's config proves `CONFIG_VLAN_8021Q=y` (built-in);
/// - the running kernel's module metadata proves `8021q` is built in
///   (`modules.builtin`) or installed and loadable (`modules.dep` entry whose
///   module file is present on disk, or the standard module directory).
///
/// `CONFIG_VLAN_8021Q=m` alone is deliberately not proof: a host whose module
/// files were removed (the #1398 node3 failure) still carries that config line
/// while `ip link add ... type vlan` fails with "Unknown device type". If none
/// of the facts above can be read, the probe fails closed and reports no
/// support.
pub fn probe_vlan_8021q_support() -> bool {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|release| release.trim().to_string())
        .filter(|release| !release.is_empty() && !release.contains('/') && !release.contains(".."));
    let mut config_paths = Vec::new();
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
        release.as_deref(),
    )
}

fn vlan_module_filename_matches(name: &str) -> bool {
    name == "8021q.ko" || name.starts_with("8021q.ko.")
}

fn kernel_config_proves_builtin_vlan(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    content
        .lines()
        .any(|line| line.trim() == "CONFIG_VLAN_8021Q=y")
}

fn modules_builtin_lists_vlan(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    content.lines().any(|line| {
        line.trim()
            .rsplit('/')
            .next()
            .is_some_and(vlan_module_filename_matches)
    })
}

fn modules_dep_has_existing_vlan_module(modules_root: &Path) -> bool {
    if let Ok(content) = std::fs::read_to_string(modules_root.join("modules.dep")) {
        for line in content.lines() {
            let Some((module_path, _dependencies)) = line.split_once(':') else {
                continue;
            };
            let module_path = module_path.trim();
            let filename = module_path.rsplit('/').next().unwrap_or(module_path);
            if vlan_module_filename_matches(filename) && modules_root.join(module_path).is_file() {
                return true;
            }
        }
    }
    // Fallback for hosts whose modules.dep is absent/stale: check the standard
    // 8021q module location directly. The file must exist, so a kernel config
    // or stale metadata that references a removed module cannot false-pass.
    if let Ok(entries) = std::fs::read_dir(modules_root.join("kernel/net/8021q")) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if vlan_module_filename_matches(name) && entry.path().is_file() {
                    return true;
                }
            }
        }
    }
    false
}

fn probe_vlan_8021q_support_from_paths(
    sys_module_path: &Path,
    proc_vlan_path: &Path,
    config_paths: &[PathBuf],
    module_roots: &[PathBuf],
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
            || modules_dep_has_existing_vlan_module(&base)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_detects_loaded_builtin_and_installable_8021q() {
        let base = tempfile::tempdir().unwrap();
        let sys_module = base.path().join("sys-module-8021q");
        let proc_vlan = base.path().join("proc-net-vlan");
        let no_configs: Vec<PathBuf> = Vec::new();
        let no_roots: Vec<PathBuf> = Vec::new();

        // Nothing provable: fail closed.
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &no_roots,
            Some("6.8.0-test"),
        ));

        // Loaded module or initialized built-in support exposes sysfs/proc.
        std::fs::create_dir_all(&sys_module).unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &no_roots,
            Some("6.8.0-test"),
        ));
        std::fs::remove_dir(&sys_module).unwrap();
        std::fs::create_dir_all(&proc_vlan).unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &no_roots,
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
            Some("6.8.0-test"),
        ));
        let module_config = base.path().join("config-m");
        std::fs::write(&module_config, "CONFIG_VLAN_8021Q=m\n").unwrap();
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            std::slice::from_ref(&module_config),
            &no_roots,
            Some("6.8.0-test"),
        ));

        // modules.builtin proves built-in support.
        let release = "6.8.0-test";
        let module_root = base.path().join("lib-modules");
        let release_dir = module_root.join(release);
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::write(
            release_dir.join("modules.builtin"),
            "kernel/net/8021q/8021q.ko\n",
        )
        .unwrap();
        let roots = vec![module_root.clone()];
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            Some(release),
        ));
        std::fs::remove_file(release_dir.join("modules.builtin")).unwrap();
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            Some(release),
        ));

        // A modular kernel is supported only when the module file is really
        // present for autoloading, even if modules.dep mentions it.
        let module_path = "kernel/net/8021q/8021q.ko.zst";
        std::fs::write(
            release_dir.join("modules.dep"),
            format!("{module_path}: kernel/net/8021q/8021q.ko.zst\n"),
        )
        .unwrap();
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            Some(release),
        ));
        let module_file = release_dir.join(module_path);
        std::fs::create_dir_all(module_file.parent().unwrap()).unwrap();
        std::fs::write(&module_file, b"module").unwrap();
        assert!(probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            Some(release),
        ));

        // A malformed kernel release or missing metadata never causes a panic
        // and never falsely proves support.
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            Some("../escape"),
        ));
        assert!(!probe_vlan_8021q_support_from_paths(
            &sys_module,
            &proc_vlan,
            &no_configs,
            &roots,
            None,
        ));
    }
}
