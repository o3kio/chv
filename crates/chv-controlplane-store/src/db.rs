use serde::Deserialize;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use thiserror::Error;

pub type StorePool = SqlitePool;

const DEFAULT_MAX_CONNECTIONS: u32 = 16;
const DEFAULT_ACQUIRE_TIMEOUT_SECS: u64 = 5;
const DEFAULT_MIGRATIONS_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../cmd/chv-controlplane/migrations"
);
const BACKUP_DIR: &str = "/var/lib/chv/backups";
const MAX_BACKUPS: usize = 10;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database connection error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error("{entity} with id '{id}' not found")]
    NotFound { entity: &'static str, id: String },
    #[error("stale generation for {entity} '{id}': incoming {incoming} not newer than current")]
    StaleGeneration {
        entity: &'static str,
        id: String,
        incoming: i64,
    },
    #[error("stale version for {entity} '{id}': expected {expected}, current {current}")]
    StaleVersion {
        entity: &'static str,
        id: String,
        current: i64,
        expected: i64,
    },
    #[error("conflict on {entity} '{id}': {reason}")]
    Conflict {
        entity: &'static str,
        id: String,
        reason: String,
    },
    /// A snapshot marker patch requested a name that diverges from the name
    /// recorded on the owning operation (`operations.correlation_id`).
    ///
    /// Distinct from [`Self::Conflict`] so the service can refuse the replay
    /// without terminalising the shared operation: this is a stale/incorrect
    /// request, not a live-owner contention that must fail the refused
    /// operation (#993).
    #[error(
        "snapshot name mismatch on volume '{volume_id}' for operation {operation_id}: \
         recorded '{recorded}', requested '{requested}'"
    )]
    SnapshotNameMismatch {
        volume_id: String,
        operation_id: String,
        recorded: String,
        requested: String,
    },
    #[error("invalid store configuration: {reason}")]
    InvalidConfiguration { reason: String },
    #[error("not implemented: {reason}")]
    NotImplemented { reason: &'static str },
}

#[derive(Debug, Clone, Deserialize)]
pub struct ControlPlaneStoreConfig {
    pub database_url: String,
    #[serde(default = "default_migrations_dir")]
    pub migrations_dir: PathBuf,

    #[serde(default = "default_max_connections")]
    pub max_connections: u32,

    #[serde(default = "default_acquire_timeout_secs")]
    pub acquire_timeout_secs: u64,
}

fn default_max_connections() -> u32 {
    DEFAULT_MAX_CONNECTIONS
}

fn default_acquire_timeout_secs() -> u64 {
    DEFAULT_ACQUIRE_TIMEOUT_SECS
}

fn default_migrations_dir() -> PathBuf {
    PathBuf::from(DEFAULT_MIGRATIONS_DIR)
}

pub fn build_connect_options(
    config: &ControlPlaneStoreConfig,
) -> Result<SqliteConnectOptions, StoreError> {
    Ok(SqliteConnectOptions::from_str(&config.database_url)?
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .pragma("foreign_keys", "ON")
        .pragma("mmap_size", "0")
        .busy_timeout(Duration::from_secs(5)))
}

pub fn build_pool_options(config: &ControlPlaneStoreConfig) -> SqlitePoolOptions {
    SqlitePoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(Duration::from_secs(config.acquire_timeout_secs))
}

pub async fn connect_pool(config: &ControlPlaneStoreConfig) -> Result<StorePool, StoreError> {
    let connect_options = build_connect_options(config)?;
    let pool = build_pool_options(config)
        .connect_with(connect_options)
        .await?;

    // Run a quick integrity check on startup to detect corruption early
    let result: String = sqlx::query_scalar("PRAGMA integrity_check(1)")
        .fetch_one(&pool)
        .await?;
    if result != "ok" {
        return Err(StoreError::InvalidConfiguration {
            reason: format!("database integrity check failed: {}", result),
        });
    }

    // The sqlite file is created with the process umask (typically 0644 for
    // group/world read): tighten to owner-only. The `-wal` and `-shm`
    // sidecars are tightened too — SQLite creates them on first write with
    // the same umask, and the WAL carries committed data. Best-effort — a
    // memory database, a missing file, or a permission problem must not
    // fail startup, but the failure is logged so a misconfigured deployment
    // is visible.
    if let Some(path) = sqlite_file_path(&config.database_url) {
        let mut targets = vec![path.clone()];
        let mut wal = path.clone().into_os_string();
        wal.push("-wal");
        targets.push(wal.into());
        let mut shm = path.into_os_string();
        shm.push("-shm");
        targets.push(shm.into());
        for target in targets {
            if !target.exists() {
                continue;
            }
            if let Err(error) = tighten_file_mode(&target) {
                tracing::warn!(
                    path = %target.display(),
                    error = %error,
                    "cannot tighten control-plane database file permissions"
                );
            }
        }
    }

    Ok(pool)
}

/// Extracts the on-disk database path from a `sqlite://` URL, if any
/// (memory databases and URLs without a file component return `None`).
fn sqlite_file_path(url: &str) -> Option<PathBuf> {
    let stripped = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))?;
    let stripped = stripped.split('?').next().unwrap_or("");
    if stripped.is_empty() || stripped == ":memory:" {
        return None;
    }
    Some(PathBuf::from(stripped))
}

#[cfg(unix)]
fn tighten_file_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)?;
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() & !0o077);
    std::fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn tighten_file_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

pub fn migrations_path(config: Option<&ControlPlaneStoreConfig>) -> Cow<'_, Path> {
    match config {
        Some(config) => Cow::Borrowed(config.migrations_dir.as_path()),
        None => Cow::Borrowed(Path::new(DEFAULT_MIGRATIONS_DIR)),
    }
}

pub async fn migrator(
    config: Option<&ControlPlaneStoreConfig>,
) -> Result<sqlx::migrate::Migrator, StoreError> {
    Ok(sqlx::migrate::Migrator::new(migrations_path(config).as_ref()).await?)
}

async fn has_pending_migrations(
    pool: &StorePool,
    migrator: &sqlx::migrate::Migrator,
) -> Result<bool, sqlx::Error> {
    let migrations_table_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await?;
    let applied: Vec<i64> = if migrations_table_exists == 0 {
        Vec::new()
    } else {
        sqlx::query_scalar::<sqlx::Sqlite, i64>("SELECT version FROM _sqlx_migrations")
            .fetch_all(pool)
            .await?
    };

    let applied_set: HashSet<i64> = applied.into_iter().collect();

    for migration in migrator.iter() {
        if migration.migration_type.is_up_migration() && !applied_set.contains(&migration.version) {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Copies the database to `backup_path` as an owner-only (`0600`) file.
///
/// The database contains encrypted (and legacy plaintext) credentials, so a
/// pre-migration backup must never be group/world readable. On Unix the
/// destination is created `0600` and then set explicitly to `0600` because an
/// existing file may carry broader bits from an earlier run. Any failure to
/// enforce the mode attempts to remove the partial file (best effort; if the
/// removal itself fails, the file is empty and contains no data) and returns
/// the error, so the caller skips the backup.
#[cfg(unix)]
fn copy_database_backup(db_path: &Path, backup_path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut source = std::fs::File::open(db_path)?;
    let mut backup = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(backup_path)?;

    if let Err(error) = backup.set_permissions(std::fs::Permissions::from_mode(0o600)) {
        drop(backup);
        let _ = std::fs::remove_file(backup_path);
        return Err(error);
    }

    if let Err(error) = std::io::copy(&mut source, &mut backup) {
        drop(backup);
        let _ = std::fs::remove_file(backup_path);
        return Err(error);
    }

    Ok(())
}

#[cfg(not(unix))]
fn copy_database_backup(db_path: &Path, backup_path: &Path) -> std::io::Result<()> {
    std::fs::copy(db_path, backup_path).map(|_| ())
}

fn rotate_backups(backup_dir: &Path, db_filename: &str, keep: usize) -> Result<(), std::io::Error> {
    let prefix = format!("{}.", db_filename);
    let suffix = ".bak";

    let mut entries: Vec<_> = std::fs::read_dir(backup_dir)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&prefix) && name.ends_with(suffix)
        })
        .collect();

    if entries.len() <= keep {
        return Ok(());
    }

    entries.sort_by_key(|a| a.file_name());

    for entry in entries.iter().take(entries.len() - keep) {
        if let Err(e) = std::fs::remove_file(entry.path()) {
            tracing::warn!(
                path = %entry.path().display(),
                error = %e,
                "failed to remove old backup during rotation"
            );
        }
    }

    Ok(())
}

pub async fn run_migrations(
    pool: &StorePool,
    config: Option<&ControlPlaneStoreConfig>,
) -> Result<(), StoreError> {
    let migrator = migrator(config).await?;

    if let Some(config) = config {
        if config.database_url.starts_with("sqlite://") && !config.database_url.contains(":memory:")
        {
            let db_path = &config.database_url["sqlite://".len()..];

            let should_backup = match std::fs::metadata(db_path) {
                Ok(meta) => meta.len() > 0,
                Err(_) => false,
            };

            if should_backup {
                let has_pending = match has_pending_migrations(pool, &migrator).await {
                    Ok(pending) => pending,
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "failed to check for pending migrations, assuming migrations are pending"
                        );
                        true
                    }
                };

                if has_pending {
                    // The database runs in WAL mode: recent commits may only
                    // exist in the `-wal` sidecar, which the file copy below
                    // does not include. Checkpoint them into the main file
                    // first so the backup is a complete snapshot; on failure
                    // continue with a warning rather than skipping the
                    // pre-migration backup entirely. The checkpoint returns a
                    // result ROW (busy, log, checkpointed) rather than an
                    // error when it cannot complete: read it and warn when
                    // frames were left behind, instead of silently copying
                    // a main file that misses recent commits.
                    match sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                        .fetch_one(pool)
                        .await
                    {
                        Ok(row) => {
                            let busy: i64 = row.try_get(0).unwrap_or(0);
                            if busy != 0 {
                                tracing::warn!(
                                    busy,
                                    "WAL checkpoint was busy before backup; backup may miss recent commits"
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "failed to checkpoint WAL before backup; backup may miss recent commits"
                            );
                        }
                    }
                    let backup_dir = Path::new(BACKUP_DIR);
                    if let Err(e) = std::fs::create_dir_all(backup_dir) {
                        tracing::error!(
                            error = %e,
                            backup_dir = %backup_dir.display(),
                            "failed to create backup directory, continuing without backup"
                        );
                    } else {
                        let timestamp_format = time::macros::format_description!(
                            "[year][month][day][hour][minute][second]"
                        );
                        let timestamp = time::OffsetDateTime::now_utc()
                            .format(&timestamp_format)
                            .unwrap_or_default();
                        let db_filename = Path::new(db_path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("controlplane.db");
                        let backup_path =
                            backup_dir.join(format!("{}.{}.bak", db_filename, timestamp));

                        match copy_database_backup(Path::new(db_path), &backup_path) {
                            Ok(_) => {
                                tracing::info!(
                                    backup_path = %backup_path.display(),
                                    "created pre-migration database backup"
                                );

                                if let Err(e) = rotate_backups(backup_dir, db_filename, MAX_BACKUPS)
                                {
                                    tracing::warn!(
                                        error = %e,
                                        "failed to rotate old backups"
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::error!(
                                    error = %e,
                                    "failed to create pre-migration backup of database, continuing"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    preflight_0105_vm_nic_addressing_unique(pool).await?;
    preflight_0114_certificate_serial_global_uniqueness(pool).await?;
    #[cfg(test)]
    if POST_PREFLIGHT_DUPLICATE_INJECTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        sqlx::query(
            "INSERT INTO vm_nic_desired_state \
             (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES ('nic-race', 'vm-dup', 'net-a', '02:00:00:00:00:21', '10.0.0.21')",
        )
        .execute(pool)
        .await?;
    }
    #[cfg(test)]
    if POST_PREFLIGHT_SERIAL_DUPLICATE_INJECTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        sqlx::query(
            "INSERT INTO node_certificate_issued_serials (node_id, serial, kind, issued_at) \
             VALUES ('node-serial-race', 'serial-race-dup', 'client', '2026-01-01T00:00:00Z')",
        )
        .execute(pool)
        .await?;
    }
    match migrator.run(pool).await {
        Ok(()) => Ok(()),
        Err(migration_error) => {
            // A concurrent writer may insert a conflicting row after the
            // preflight scan and before the unique-index migration commits.
            // Re-run the diagnostic scans so the operator still receives the
            // actionable conflict report instead of a generic SQLite
            // constraint error; the failed migration transaction leaves the
            // database at its pre-migration schema and version.
            match preflight_0105_vm_nic_addressing_unique(pool).await {
                Err(StoreError::InvalidConfiguration { reason }) => {
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "{reason} (the migration attempt failed with: {migration_error})"
                        ),
                    });
                }
                Err(other) => return Err(other),
                Ok(()) => {}
            }
            match preflight_0114_certificate_serial_global_uniqueness(pool).await {
                Err(StoreError::InvalidConfiguration { reason }) => {
                    Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "{reason} (the migration attempt failed with: {migration_error})"
                        ),
                    })
                }
                Err(other) => Err(other),
                Ok(()) => Err(StoreError::Migration(migration_error)),
            }
        }
    }
}

#[cfg(test)]
pub(crate) static POST_PREFLIGHT_DUPLICATE_INJECTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) static POST_PREFLIGHT_SERIAL_DUPLICATE_INJECTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

async fn sqlite_table_exists(pool: &StorePool, table: &str) -> Result<bool, StoreError> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'table' AND name = ?",
    )
    .bind(table)
    .fetch_one(pool)
    .await?;
    Ok(count > 0)
}

/// Fail-closed preflight for `0105_vm_nic_addressing_unique`.
///
/// `CREATE UNIQUE INDEX` aborts with a generic SQLite constraint error when a
/// pre-0105 database already contains duplicate per-VM NIC MACs or duplicate
/// same-network IPs. Scan before applying the migration so operators receive
/// an actionable diagnostic naming the conflicting VM/network/columns/NIC rows,
/// and so the database stays untouched at its pre-0105 schema instead of being
/// left with a partial migration attempt. Rows are never deleted or rewritten
/// automatically.
async fn preflight_0105_vm_nic_addressing_unique(pool: &StorePool) -> Result<(), StoreError> {
    if sqlite_table_exists(pool, "_sqlx_migrations").await? {
        let applied: Option<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE version = 105")
                .fetch_optional(pool)
                .await?;
        if applied.is_some() {
            return Ok(());
        }
    }
    if !sqlite_table_exists(pool, "vm_nic_desired_state").await? {
        return Ok(());
    }

    let mut conflicts = Vec::new();
    let duplicate_macs = sqlx::query(
        "SELECT vm_id, lower(trim(mac_address)) AS normalized_mac, \
                group_concat(nic_id, ', ') AS nic_ids \
         FROM vm_nic_desired_state \
         WHERE mac_address IS NOT NULL AND trim(mac_address) <> '' \
         GROUP BY vm_id, lower(trim(mac_address)) \
         HAVING COUNT(*) > 1 \
         ORDER BY vm_id, normalized_mac",
    )
    .fetch_all(pool)
    .await?;
    for row in duplicate_macs {
        let vm_id: String = row.try_get("vm_id")?;
        let normalized_mac: String = row.try_get("normalized_mac")?;
        let nic_ids: String = row.try_get("nic_ids")?;
        conflicts.push(format!(
            "duplicate MAC column mac_address on vm_id '{vm_id}' normalized_mac '{normalized_mac}' (nic_ids: {nic_ids})"
        ));
    }

    let duplicate_ips = sqlx::query(
        "SELECT vm_id, network_id, trim(ip_address) AS normalized_ip, \
                group_concat(nic_id, ', ') AS nic_ids \
         FROM vm_nic_desired_state \
         WHERE ip_address IS NOT NULL AND trim(ip_address) <> '' \
         GROUP BY vm_id, network_id, trim(ip_address) \
         HAVING COUNT(*) > 1 \
         ORDER BY vm_id, network_id, normalized_ip",
    )
    .fetch_all(pool)
    .await?;
    for row in duplicate_ips {
        let vm_id: String = row.try_get("vm_id")?;
        let network_id: String = row.try_get("network_id")?;
        let normalized_ip: String = row.try_get("normalized_ip")?;
        let nic_ids: String = row.try_get("nic_ids")?;
        conflicts.push(format!(
            "duplicate IP column ip_address on vm_id '{vm_id}' network_id '{network_id}' normalized_ip '{normalized_ip}' (nic_ids: {nic_ids})"
        ));
    }

    if !conflicts.is_empty() {
        return Err(StoreError::InvalidConfiguration {
            reason: format!(
                "cannot apply migration 0105_vm_nic_addressing_unique: vm_nic_desired_state contains addressing rows that violate the new per-VM MAC and same-network IP uniqueness indexes; no rows were modified and the database remains at its pre-0105 state. Conflicting rows: {}. Resolve or remove the conflicting NIC rows and restart so the migration can run.",
                conflicts.join("; ")
            ),
        });
    }
    Ok(())
}

/// Fail-closed preflight for `0114_certificate_serial_global_uniqueness`.
///
/// `CREATE UNIQUE INDEX` aborts with a generic SQLite constraint error when a
/// pre-0114 database already holds the same issued certificate serial on more
/// than one node or kind. Scan before applying the migration so operators get
/// an actionable diagnostic naming the duplicated serial and every holder, and
/// so the database stays untouched at its pre-0114 schema. Rows are never
/// deleted or rewritten automatically: revocation is keyed by serial alone, so
/// an operator must resolve which issuance owns the serial.
async fn preflight_0114_certificate_serial_global_uniqueness(
    pool: &StorePool,
) -> Result<(), StoreError> {
    if sqlite_table_exists(pool, "_sqlx_migrations").await? {
        let applied: Option<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE version = 114")
                .fetch_optional(pool)
                .await?;
        if applied.is_some() {
            return Ok(());
        }
    }
    if !sqlite_table_exists(pool, "node_certificate_issued_serials").await? {
        return Ok(());
    }

    let duplicate_serials = sqlx::query(
        "SELECT serial, group_concat(node_id || ':' || kind, ', ') AS holders \
         FROM node_certificate_issued_serials \
         GROUP BY serial \
         HAVING COUNT(*) > 1 \
         ORDER BY serial",
    )
    .fetch_all(pool)
    .await?;
    if duplicate_serials.is_empty() {
        return Ok(());
    }

    let mut conflicts = Vec::new();
    for row in duplicate_serials {
        let serial: String = row.try_get("serial")?;
        let holders: String = row.try_get("holders")?;
        conflicts.push(format!(
            "duplicate serial '{serial}' issued to holders: {holders}"
        ));
    }
    Err(StoreError::InvalidConfiguration {
        reason: format!(
            "cannot apply migration 0114_certificate_serial_global_uniqueness: node_certificate_issued_serials contains serials issued to more than one node or certificate kind, which violate the new global serial uniqueness index; no rows were modified and the database remains at its pre-0114 state. Conflicting rows: {}. Resolve or remove the conflicting issued-serial rows and restart so the migration can run.",
            conflicts.join("; ")
        ),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn pre_migration_backup_is_owner_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("controlplane.db");
        std::fs::write(&source, b"encrypted credential rows").expect("write source");
        // A typical SQLite file created under the process umask.
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644))
            .expect("widen source mode");

        let backup = dir.path().join("controlplane.db.20260101000000.bak");
        copy_database_backup(&source, &backup).expect("copy backup");
        assert_eq!(
            std::fs::metadata(&backup)
                .expect("backup metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "a newly created pre-migration backup must be owner-only"
        );

        // An existing backup with broader bits must be tightened too.
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o644))
            .expect("widen backup mode");
        copy_database_backup(&source, &backup).expect("overwrite backup");
        assert_eq!(
            std::fs::metadata(&backup)
                .expect("backup metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "an existing pre-migration backup must be tightened to owner-only"
        );
        assert_eq!(
            std::fs::read(&backup).expect("read backup"),
            b"encrypted credential rows"
        );
    }
}
