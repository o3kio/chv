# Compatibility Matrix

## Purpose
Track supported version combinations for a tested node bundle.

Related contracts:

- [Authority-mode feature matrix](mode-feature-matrix.md) — what `legacy`,
  `core-managed`, and `core-native` each compose, and the legacy removal
  target.
- [ADR-050: Retire the Legacy Lifecycle Authority Mode](../adr/050-retire-legacy-authority.md)
  — legacy deprecation/freeze, migration route, and rollback boundary.
- [Legacy authority retirement inventory](legacy-authority-retirement.md) —
  parity-gap checklist and removal exit criteria (`#1050`).
- [Upgrade CHV](../../install/upgrade.md#rollback) — forward-only upgrade and
  manual rollback procedure.
- [BFF HTTP API versioning](bff-http-api-versioning.md) — the `/v1` contract,
  additive vs breaking changes, and the deprecation policy.

## Required dimensions
- control plane version
- `chv-agent` version
- Volvisor API and daemon version for bundles that integrate it
- `chv-stord` version
- `chv-nwd` version
- Cloud Hypervisor version
- host helper bundle version

## Rules
- each supported node bundle must be testable as a versioned unit
- independent component upgrade is allowed only when this matrix explicitly permits it
- rollback targets must also exist in this matrix; none is listed or qualified
  today, and `legacy` authority is not a supported rollback target

## Legacy authority mode and rollback boundary

`authority_mode = "legacy"` is **deprecated and frozen** (#1050/ADR-050). It is
a single-host, compatibility-only path with the ADR-050 cluster-1.0 gates off;
it is not a supported target for new features or multi-host deployments, and
legacy with any fenced gate or `deployment.topology = "multi-host"` fails closed
at config load.

- **Migration route:** existing legacy nodes transition through the
  checksum-bound NodeCache import/cutover (`cellhv-nodecache-migration` /
  `StartupTransaction`; see the
  [NodeCache migration contract](../cellhv-nodecache-migration.md) and
  [startup authority coordinator](../cellhv-core-startup-authority.md)), not a
  raw `authority_mode` config edit. A raw flip leaves legacy-only VMs unmanaged
  or refused by Core rather than importing them.
- **Rollback:** package upgrade is forward only, and downgrade/rollback is
  unqualified. `legacy` is **not** a supported rollback target for
  Core-managed nodes or features. Editing the config back to `legacy` does not
  revert Core authority, journals, or schema state, and Core-managed state and
  features are not restored to legacy authority. Keep `/var/lib/chv` and
  `/etc/chv` data/backups; pre-removal binaries cannot read newer schema state,
  so state that depends on a newer schema is roll-forward-only. No tested
  rollback target or committed removal-era version table is claimed here.
- **Removal status:** no removal date is recorded. `#1050` remains
  **OPEN/NO-GO**; the 2027-06-30 target remains a gate that may slip only by
  amendment to ADR-050, and no published release has removed legacy.

## Suggested table shape

| Control Plane | chv-agent | Volvisor API/daemon | chv-stord | chv-nwd | Cloud Hypervisor | Host Bundle | Status | Notes |
|---|---|---|---|---|---|---|---|---|
| 0.1.x | 0.1.x | — | 0.1.x | 0.1.x | pinned | 0.1.x | current | Legacy storage implementation |
| TBD | TBD | pinned pair | transition only | TBD | pinned | TBD | planned | Volvisor integration; qualify before support |

## Versioning guidance
- use explicit compatibility ranges where possible
- do not allow silent semantic drift across RPC contracts
- clients run the build handshake against `GET /api/v1/version`; same-major
  build skew warns and a schema mismatch is refused unless
  `--allow-version-mismatch` is set (see
  [BFF HTTP API versioning](bff-http-api-versioning.md))
- bump API version namespaces when backward compatibility breaks
