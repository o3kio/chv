# Issue #1253: Wave 6 L3b direct-kernel snapshot/restore and migration-blocker evidence

**Date:** 2026-12-27
**Verdict:** **NOT QUALIFIED / BLOCKED at snapshot creation.** This bounded
full-stack run on candidate
`35881aed689bbef505b81083bf0c9783ec061888` proved live direct-kernel boot and
persisted boot-identity/artifact verification through the real
`chvctl -> BFF -> CP -> agent -> nwd` path with pinned Cloud Hypervisor v53.0
and `/dev/kvm`. Every full-stack snapshot creation attempt (the primary plus
ten planned refusal snapshots) then failed terminally with `INTERNAL`: the
agent requested `PUT /api/v1/vm.snapshot` with a destination directory leaf
that did not exist, and pinned CH v53.0 returned HTTP 500 because it requires
the snapshot destination directory to already exist. A standalone reproduction
against the same CH binary confirmed that a missing destination directory
fails with `Destination is not a directory` and creates nothing, while a
pre-created destination directory returns HTTP 204 and writes `config.json`,
`memory-ranges`, and `state.json`. This is a product defect in the candidate
snapshot path, not a harness setup error: `resolve_new_snapshot_destination`
intentionally leaves the destination leaf absent for the hypervisor, whose
runtime behavior does not create it.

Consequently no snapshot artifacts were produced, and the live restore refusal
matrix and successful restore/resume were not exercised end to end. All ten
planned refusal restore calls and the primary restore call were rejected
synchronously by the BFF observed-power-state gate with HTTP 400
`VM observed power state is unknown (core-managed); verify the VM is stopped
before restoring a snapshot (code: BAD_REQUEST)` before Core validation or
operation journaling. Typed Core `BOOT_*` restore refusal codes, durable
restore markers, fresh restored-paused CH spawn, and resumed guest heartbeat
therefore remain **unproven live**. Cross-host migration was not attempted:
the deployment has one node only, and the merged Wave 6 L2 qualification
already records a production-default CH v53.0 seccomp `SIGSYS` blocker on
`open` in `migration-worker` for TLS migration; ADR-056 forbids unencrypted
`tcp:` fallback and `--seccomp false` is diagnostic only, never qualification.
Per the Wave 6 evidence-lane rule, this run records the failure and blocker
without changing production code or claiming qualification. Issue `#1253`
stays open and direct-kernel boot remains **CODE-SUPPORTED, UNQUALIFIED**.

**Scope disclosure:** This is a docs/evidence-only lane on branch
`evidence/1253-snapshot-migration` from `origin/main` at `35881aed`. It
changed no production code, migrations, proto/generated files, CLI/UI, or
capability tokens, and committed no harness. The live harness was external
under `/tmp/opencode/qual-1253-snap-mig` and is preserved there; no temporary
Rust integration test was added to the worktree. The host's system CHV stack
and `/run/chv/nwd` / `/var/lib/chv/nwd` state were backed up before the run
and restored afterward (all four system services active, CHV listeners and
`/run/chv/nwd` restored). The three pre-existing unrelated lab Cloud Hypervisor
PIDs `1426518`, `1426521`, and `1426525` were unchanged and still alive when
the run finished. Deploy teardown reported `FORBIDDEN: 3 cloud-hypervisor
process(es) remain`, listing exactly those three pre-existing lab PIDs; it did
not identify a leaked qualification VMM. The scenario's cold-start CH PID
`3564314` is not running and the preserved failed deployment directory contains
no live VMM.

## Environment and artifacts

| Item | Value |
|------|-------|
| Candidate commit | `35881aed689bbef505b81083bf0c9783ec061888` (`origin/main` base; branch `evidence/1253-snapshot-migration`) |
| Release binaries staged at `/var/lib/chv-qual/bin` | `chv-controlplane` `e9246d946bc486674e973c0496b45cea518ed60e28af1aecd671da48926382a6`; `chv-agent` `489b2518484f3ed835c8e5311849cf8f31ec916d9b2c79efd8aceafa65a6281c`; `chv-stord` `0f7638b1e98bd8d970882e04628f1d395f1049a85b51c2d3e7be46f7563c8da7`; `chv-nwd` `34b91333d5259e2e084c43b3a41aad254eca59be7ae08f9ff6f04c2f055dc979`; `chvctl` `842377e4afdcd03acb91db6dc196958214abe0ea901cef315ef1ca1713ae0496` |
| Host | Ubuntu 24.04.5 LTS, x86_64, 32 CPUs, 64 GiB RAM, host kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Hypervisor | `/usr/local/bin/cloud-hypervisor` (`/usr/bin/cloud-hypervisor` symlink), `cloud-hypervisor v53.0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Qualification firmware staged | `/var/lib/chv/hypervisor-fw`, 4,194,304 bytes, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Direct-kernel image | `/var/lib/chv-qual/images/ubuntu-noble-direct.raw`, sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584` |
| Image import | image_id `61a4fe92915daa0394a3c396a5acc1d6`, name `ubuntu-noble-direct` |
| Boot-set manifest digest | `sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| Managed kernel object | 15,083,912 bytes, sha256 `41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`, release `6.8.0-147-generic` |
| Managed initramfs object | 30,707,872 bytes, sha256 `bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186` |
| Boot cmdline / architecture | `console=ttyS0 root=/dev/vda1 rw` / `x86_64` |
| VM | `9998059d35ccb9da8582eed71da86c91` (`qual-direct-1253`), node `qual-node-1` |
| Platform identity | UUID `b6bf180d-0d1d-4d5a-a7bd-8546690183c9`, serial `9998059d35ccb9da8582eed71da86c91` |
| Stack process IDs | CP `3371590`, STORD `3371734`, NWD `3371812`, AGENT `3371891` |
| Initial VM CH process / guest marker | CH PID `3374588`; guest `boot_id=4cc15215-6c11-4209-b7c1-719140839805`, kernel `6.8.0-147-generic`, root `/dev/vda1`, DMI UUID/serial matching platform identity |
| Post-restore-failure cold start | CH PID `3564314`; fresh Linux banner and guest `boot_id=8c822dc7-8db4-4503-9c3e-e5b93a980965` (a cold respawn, not a restored snapshot) |
| Wrapper interval (UTC) | `2026-12-27T15:40:39Z` to `2026-12-27T16:12:56Z`; scenario export finished `2026-12-27T16:12:50Z` |
| Scenario result | `scenario_rc=1`, `qual_errors=123`, `qual_warnings=1`; deploy fixture setup `[QUAL] errors=0 warnings=0`; `deploy rc=1` |
| Live run log | `/tmp/opencode/qual-1253-snap-mig/live-run.log`, sha256 `286238c5b2b62430f70f5b21bea702d680e4d60d4135f4da1e85d9409518a225` |
| Wrapper log | `/tmp/opencode/qual-1253-snap-mig/wrapper.log`, sha256 `e67b1c9de46c2ebc6ead7a8db5d31a626eadc1479b534a695a3e391b798d110a` |
| Evidence export | `/tmp/opencode/qual-1253-snap-mig/artifacts/run-20261227T154115Z/` (382 files, 54 directories, 436 entries, 0 symlinks, 53 MiB; sibling `latest` symlink points to it) |
| Preserved failed deployment | `/var/lib/chv-qual/deployments/chv-qual-failed-chv-qual-r04U8g` (empty `snapshots/`, VM disk/config/sidecar/console retained for post-mortem) |
| System backup | `/tmp/opencode/qual-1253-snap-mig/system-backup-20261227T154039Z/` |

Key archived evidence files and sha256 values:

| Artifact | sha256 |
|----------|--------|
| `result.txt` | `f7d22d708cc04c2a6b10830b42fcc9d4fdcb15600807d0df5780962e26749ef3` |
| `logs/agent.log` | `f1531d0cd4552b408d4dc70405b7aa66eafd366a626026a557a7fc9863d3f8ac` |
| `logs/controlplane.log` | `5539b07ed0574241d7c0f1c0dc8d5f8295052031e7512f29ae8bd02869f3f8d9` |
| `logs/nwd.log` | `b475b3f7f83cae777d13e1b626bf13dbc38fc8a271ab96798ac3e6654ec8af61` |
| `logs/stord.log` | `daf20c17408bf4156942712dd85e3fc3f52560ac2563cc847cb4b12c880cbbe5` |
| `db/operations.txt` | `907ffdb6788c2fba7f1f0032df0c651223346348eaee9c74cb1f3540252d63de` |
| `db/vm-snapshots-rows.txt` | `d8753cf08a800b9c1f45de8b6681e2c49b8d90691e6258dd9d452d3e4d0f1627` |
| `direct/snapshot-list.json` | `d47339e608217374ec6966508319ab2856a513814b73f03a1fc0cd50f9f5d41d` |
| `direct/vm-get-initial.json` | `1e321a42a9f57767133b0e7d47434134d5ec9e71393f63a7ee7616971e419f9b` |
| `direct/boot-set-manifest.json` | `7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| `direct/persisted-bundle-baseline.txt` | `cdacf3f65054375a65ad00c7630b140ad997a23fbab3acbb7852e0864f92194a` |
| `vms/9998059d35ccb9da8582eed71da86c91/vm-config.json` | `f26f82c1cd66397a7bdad2e70527d44601be22656c8cc29af4ee029d45fae77d` |
| `vms/9998059d35ccb9da8582eed71da86c91/vm-boot-identity.json` | `9c11be2ba5cfe49ecfaf62d9c8a486a8c82f0255b609926a13d743d06cdf29fd` |
| `states/direct-initial.verify.txt` | `f6caf75d82e86d43d4306b9abdf8de9c655904e05a4b144e3adaee83ad8d1275` |
| `states/stopped-before-refusals.verify.txt` | `9bf03848467a22fac2cf1cc3524d47122b6320119fd64d6fe48a10b02388a80a` |
| `states/after-all-refusals-stopped.verify.txt` | `9bf03848467a22fac2cf1cc3524d47122b6320119fd64d6fe48a10b02388a80a`; persisted config, sidecar, manifest, kernel/initramfs/firmware objects, cmdline, payload, and platform identity matched baseline (`verify_ok=1`) |

Standalone CH reproduction artifacts:
`/tmp/opencode/qual-1253-snap-mig/standalone/ch-snap-test.py`, sha256
`ab633f3c3c592593db4dba684f0a7e5382338b220de7ae05bff084165d240b10`, and
`/tmp/opencode/qual-1253-snap-mig/standalone-ch-snapshot-destination.log`,
sha256 `6c05e9cedc22698a21acc999f17652240d439a838b3493f469602531e9c249ce`
(the standalone `/tmp/opencode/ch-snap-test` workdir was removed after the run).

External harness copies are archived under
`/tmp/opencode/qual-1253-snap-mig/artifacts/run-20261227T154115Z/harness/`
and remain outside git:
`run-qualification.sh` sha256 `973331eedd893fb0984974f33aa55addb6320e09c7a750b1f5960756da7a0b81`,
`snapshot-migration.sh` sha256 `5580543b289a22915ef2bda8b4e4f8c29146422a6b527f05e866b6818574e587`,
`verify_state.py` sha256 `d9a64a6802b05c3657496cdeb6b5de1a99d49bacbab1a174b60af9b7c992df54`,
`mutate_case.py` sha256 `8334eefbbc4b365253401c45582a11f3cc54e853e80d2f8c446432f6473cfe21`,
`marker-user-data.yaml` sha256 `183257354d5d0b7389d93ee3e7a6eb66d70c1ee301a9b835e339153097095c95`.

## Command and result

```bash
cd /tmp/opencode/chv-1253-snap-mig
/tmp/opencode/qual-1253-snap-mig/run-qualification.sh
# wrapper backs up and stops the host CHV stack, exports /run/chv/nwd and
# /var/lib/chv/nwd, then runs:
#   GUEST_IMAGE=noble-server-cloudimg-amd64.img \
#     scripts/integration/qual/deploy.sh --exec \
#     /tmp/opencode/qual-1253-snap-mig/snapshot-migration.sh
# deploy rc=1; fixture setup 0 errors; scenario rc=1, errors=123, warnings=1
```

The deploy fixture imported `ubuntu-noble` from
`/var/lib/chv-qual/images/noble-server-cloudimg-amd64.img` (`live-run.log`).
The scenario separately imported the raw direct-kernel image
`ubuntu-noble-direct` via BFF `/v1/images/import` using
`direct/import-request.json`, and `live-run.log` records `direct image import
HTTP status (200)`.

Standalone pinned CH reproduction:

```bash
python3 /tmp/opencode/qual-1253-snap-mig/standalone/ch-snap-test.py \
  > /tmp/opencode/qual-1253-snap-mig/standalone-ch-snapshot-destination.log 2>&1
```

### Proven live in this run

- **Full-stack direct-kernel boot contract:** through `chvctl`/BFF, the raw
  image imported as `61a4fe92915daa0394a3c396a5acc1d6`; BFF `prepare-boot`
  returned `boot_mode=direct_kernel`, `architecture=x86_64`,
  `initramfs_present=true`, `created=true`, manifest digest
  `sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`,
  and kernel release `6.8.0-147-generic`, matching prior direct-kernel
  evidence. VM create returned `boot_mode=direct_kernel` with the same digest
  and release; `chvctl vm start` booted the guest under CH v53.0. The guest
  console showed one fresh `Linux version 6.8.0-147-generic` banner, the
  `CHV-QUAL-MARKER` line with `boot_id=4cc15215-6c11-4209-b7c1-719140839805`,
  kernel `6.8.0-147-generic`, cmdline `console=ttyS0 root=/dev/vda1 rw`, root
  `/dev/vda1`, and DMI UUID/serial matching the platform identity; logind and
  recurring `CHV-QUAL-HEARTBEAT` lines followed.
- **Persisted definition/artifact verification:** the external verifier re-read
  persisted `vm-config.json` (sha256 `f26f82c1...`), `vm-boot-identity.json`
  (sha256 `9c11be2b...`), the canonical manifest under the confined
  `boot-artifacts` store, both managed kernel/initramfs objects (exact sizes
  and digests), cmdline, payload paths, and platform identity at initial boot,
  stopped-before-refusals, after-all-refusals-stopped, and restored-paused;
  every check returned `verify_ok=1` (post-stop and restored-paused checks skip
  the guest-console marker re-check). The six hashes in
  `direct/persisted-bundle-baseline.txt` (config, sidecar, manifest, kernel,
  initramfs, firmware) matched exactly in the stopped and after-refusals
  captures. BFF views showed `power_state=Running` with the same live boot
  through the snapshot failures and `power_state=Stopped` (desired-derived)
  after the stop.
- **Snapshot failure lifecycle handling:** all 11 snapshot creates paused,
  attempted `vm.snapshot`, and internally resumed the guest. The VM stayed
  `Running` on the same CH PID `3374588`, with the same guest boot_id and
  heartbeats continuing (`1 -> 682`), and persisted config/sidecar/seed/store
  bytes remained unchanged. This proves failure cleanup did not strand the
  guest paused in this run; it does not prove snapshot creation or restore.

### Blocking product defect: snapshot destination directory

All 11 full-stack snapshot creates (primary `l3b-primary` and the 10 planned
refusal snapshots) were accepted by BFF then completed with task status
`Failed`, `error_code=INTERNAL`. The agent log records for every attempt:

```text
snapshotting vm via ch api vm_id=9998059d35ccb9da8582eed71da86c91 destination=/var/lib/chv-qual/deployments/chv-qual-r04U8g/agent/vms/9998059d35ccb9da8582eed71da86c91/snapshots/<snapshot_id>
resuming vm via ch api vm_id=9998059d35ccb9da8582eed71da86c91 ...
WARN chv_agent_runtime_ch::core_runtime: vm runtime effector failed; mapping to public-safe failure code error=Internal { reason: "vm.snapshot returned unexpected status 500" }
```

No snapshot directory or artifact was created: every
`snapshots/<snapshot_id>` path was absent; the VM's `snapshots/` directory
stayed empty. Representative primary task artifact
`snapshot-ops/primary/snapshot-create.json` records
`accepted.accepted=true`, task
`SnapshotVm-b04e4282489a04cdd8894abeff16758d`, and terminal status `Failed`
with `INTERNAL`; `artifacts-after-create.txt` reports `config.json MISSING`,
`state.json MISSING`, `memory-ranges MISSING`. The CP `operations` table has
`CreateVm` and `StartVm` `Succeeded`, 11 `SnapshotVm` rows `Failed` with
`INTERNAL`, then `StopVm` and a later `StartVm` `Succeeded` (`db/operations.txt`).
The BFF `vm_snapshots` table contains 11 rows all still `status=creating`,
`size_bytes=0`, `includes_memory=1`, with the expected confined paths
(`db/vm-snapshots-rows.txt`, `direct/snapshot-list.json`). This stale
`creating` row state after terminal task failure is an additional observed
product gap.

Standalone reproduction against the same pinned CH binary isolated the cause
from the Core/BFF stack. The script started
`/usr/local/bin/cloud-hypervisor --no-shutdown --api-socket ...` with the same
direct-kernel kernel/initramfs objects and a synthetic raw disk, called
`vm.create`, `vm.boot`, `vm.pause`, then
`PUT /api/v1/vm.snapshot {"destination_url":"file:///tmp/opencode/ch-snap-test/snap-missing"}`:

```text
snapshot-missing-dir ('["Error from API","The VM could not be snapshotted","Cannot send VM snapshot","Failed to send migratable component snapshot","Destination is not a directory: \\"/tmp/opencode/ch-snap-test/snap-missing\\""]\nHTTP_STATUS=500', '')
missing-exists-after False None
```

After resuming and re-pausing, a pre-created destination directory returned
HTTP 204 and produced exactly:

```text
snapshot-precreated-dir ('HTTP_STATUS=204', '')
precreated-files ['config.json', 'memory-ranges', 'state.json']
```

Code inspection at the candidate confirms the boundary:
`resolve_new_snapshot_destination` in
`crates/chv-agent-runtime-ch/src/restore_marker.rs` creates the confined
`runtime/vms/<vm_id>/snapshots` root directories with no-follow checks, rejects
an already-existing destination leaf, and intentionally returns the absent
leaf path for the hypervisor; its unit test comment states `"the destination
leaf is created by the hypervisor, not us"`.
`ProcessCloudHypervisorAdapter::snapshot_vm_locked` in
`crates/chv-agent-runtime-ch/src/process.rs` sends `destination_url:
file://<path>` to `/api/v1/vm.snapshot`, and `expect_status` collapses the
non-2xx status to `Internal { reason: "vm.snapshot returned unexpected status
500" }` without surfacing the CH error body. Pinned CH v53.0 requires the
destination directory to exist, so the full-stack snapshot path fails
deterministically. No production workaround (pre-creating the directory or
editing code) was applied in this evidence lane. Per the shared lane rule,
this is recorded as a blocking product defect; a follow-up implementation slice
with regression coverage (and a re-run that passes before any qualification
claim) is required.

### Restore attempts: not exercised end to end

After snapshot creation failed, the harness stopped the VM. Archived BFF VM
views before every restore (`restore-refusals/*/vm-get-before.json` and
`restore-success/vm-get-before.json`) reported `power_state=Stopped` derived
from desired state (`power_state_source=desired`), but
`explicit_observed_power_state=null`, `observed_power_state=null`,
`health=Unknown`, and `runtime_status=Stopped`. The BFF restore handler in
`crates/chv-webui-bff/src/handlers/snapshots.rs` fails closed when no explicit
observed power state exists and legacy health is `Unknown`; accordingly every
one of the ten refusal restore calls and the primary restore call exited 1
with the same synchronous response:

```text
Error: API error (HTTP 400): VM observed power state is unknown (core-managed); verify the VM is stopped before restoring a snapshot (code: BAD_REQUEST)
```

No restore task was created, no operation was journaled, and no Core restore
validation ran. This observed gate behavior for a VM whose desired state was
`Stopped` but whose explicit observed state was absent/`health=Unknown` is
recorded as a second live blocker; whether it is intended fail-closed authority
semantics or a Core-observation reporting gap is not adjudicated here. The
final archived DB export later showed a `vm_observed_state` row with
`observed_power_state=Running` at `2026-12-27T16:12:50Z`, after the subsequent
cold start; it does not describe the restore-attempt window and is not evidence
that restore was attempted with a running observation.

| Refusal case | Snapshot ID | Expected Core code (if validation were reached) | Live outcome |
|--------------|-------------|--------------------------------------------------|--------------|
| `missing_snapshot_artifact` | `93aca852eaa0244e0263588e2891d1dc` | `INVALID_REQUEST` (missing `memory-ranges`) | BFF HTTP 400 `BAD_REQUEST`; mutation target absent (apply/restore `FileNotFoundError`) |
| `boot_snapshot_mismatch` | `879a43709eea22e6924d67d70cba11a4` | `BOOT_SNAPSHOT_MISMATCH` | BFF HTTP 400 `BAD_REQUEST`; snapshot `config.json` absent (apply/restore `FileNotFoundError`) |
| `identity_missing` | `9983f363006da5a726a85f861ecd1fc2` | `BOOT_IDENTITY_MISSING` | BFF HTTP 400 `BAD_REQUEST`; unlink of persisted VM sidecar `agent/vms/<vm_id>/vm-boot-identity.json` applied/restored, not validated by Core |
| `identity_invalid` | `31234c3c5183b482263cb9f7ef06e0a1` | `BOOT_IDENTITY_INVALID` | BFF HTTP 400 `BAD_REQUEST`; persisted VM sidecar malformed applied/restored, not validated by Core |
| `identity_mismatch` | `1ef95c39d175c1274bc9a4d7fc2ca595` | `BOOT_IDENTITY_MISMATCH` | BFF HTTP 400 `BAD_REQUEST`; persisted VM sidecar UUID nibble flipped applied/restored, not validated by Core |
| `payload_mismatch` | `cf301c03295564aad1e27484e980b2bf` | `BOOT_PAYLOAD_MISMATCH` | BFF HTTP 400 `BAD_REQUEST`; persisted VM sidecar cmdline appended applied/restored, not validated by Core |
| `boot_set_missing` | `9eb034e9754d375e44e698ad4c706efb` | `BOOT_ARTIFACT_SET_MISSING` | BFF HTTP 400 `BAD_REQUEST`; unlink of `boot-artifacts/sets/sha256/<digest>.json` applied/restored, not validated by Core |
| `manifest_digest_mismatch` | `724fc4ff7043815864c9ff806f77c023` | `BOOT_ARTIFACT_DIGEST_MISMATCH` | BFF HTTP 400 `BAD_REQUEST`; single byte appended to manifest file applied/restored, not validated by Core |
| `object_missing` | `fe9e3b46975e632fe8a9083c5b1a2e52` | `BOOT_ARTIFACT_UNAVAILABLE` | BFF HTTP 400 `BAD_REQUEST`; unlink of `boot-artifacts/objects/sha256/<kernel>` applied/restored, not validated by Core |
| `object_digest_mismatch` | `aa79f6b26faa600bc027ac2c39c3f386` | `BOOT_ARTIFACT_DIGEST_MISMATCH` | BFF HTTP 400 `BAD_REQUEST`; first byte of kernel object flipped applied/restored, not validated by Core |

The eight target files existed during the run; each `mutation-apply.log`
reports `existed=True`, the target sha256, and `state=backed_up_and_changed`,
and each `mutation-manifest.json` records the target path, `existed=true`,
mode, original sha256, size, and an intended backup path under
`/tmp/opencode/qual-1253-snap-mig/scratch/run-20261227T154115Z/<case>/`.
Those scratch backup files were not preserved: the archived scratch directory
contains only two empty directories for the failed cases
(`missing_snapshot_artifact`, `boot_snapshot_mismatch`). Each of the eight
applicable `mutation-restore.log` files contains `restored=1` (the manifests
themselves do not record `restored`), and each
`persisted-bundle-after-restore.txt` matches
`persisted-bundle-before-mutation.txt`; the post-refusal bundle check also
matched baseline. Exact-byte restoration is therefore supported by the
archived restore logs and before/after bundle hashes, not by retained backup
files. Because no snapshot existed, the four identity/payload
mutations targeted the persisted VM sidecar
(`agent/vms/9998059d35ccb9da8582eed71da86c91/vm-boot-identity.json`) and the
manifest/object mutations targeted the shared boot-artifact store files under
`boot-artifacts/`; these are not snapshot-local corruptions, and Core never
validated them because every restore call stopped at the BFF gate. The two
snapshot-artifact mutations could not be applied (apply and restore raised
`FileNotFoundError`), and their "unchanged" assertions passed only vacuously.
All eight applicable restore logs report `restored=1` with identical
before/after persisted-bundle hashes, and the persisted bundle matched baseline
after all refusals. None of the expected typed Core codes were
produced in this run. Likewise, no collapsed `BOOT_*` mapping,
marker/VMM-absence assertion, or successful restore/resume is claimed as
live-proven; those remain automated-test coverage only (listed below).

The primary restore attempt (`0b4a771aece28f606701ca1799598589`) also received
the same HTTP 400 gate error and no restore task or operation was created. The
harness's later `chvctl vm start` succeeded, but the
agent log shows it did a normal cold respawn (`re-derived runtime entry: no
live VMM, start will re-spawn from the persisted payload`; `re-spawning
cloud-hypervisor for stopped vm`) producing fresh CH PID `3564314`, a fresh
`Linux version` banner, and a **new** guest boot_id
`8c822dc7-8db4-4503-9c3e-e5b93a980965` in the active console log; the prior
console was rotated to `console.log.last` with boot_id
`4cc15215-6c11-4209-b7c1-719140839805`. No `restore-marker.json` ever existed,
so the harness PASS labels for "restore-marker resume" / "restore marker
cleared" were vacuous and are not evidence of restore. The run returned early
when the post-resume same-boot-id heartbeat timed out, so the harness's later
single-node self-migration refusal section was never reached or executed.

### ADR-022 §9 boundary: live vs automated-only

| ADR-022 §9 / L3b requirement | Status in this run |
|------------------------------|--------------------|
| Snapshot preserves exact v1 boot mode, boot-set digest, cmdline, payload, artifact paths, and platform identity | **Not live-proven** — snapshot creation failed in the hypervisor call before any snapshot metadata/artifacts existed; restore never reached Core. |
| Restore validates snapshot config vs persisted authorized config/boot identity and refuses missing/invalid/mismatched artifacts with typed `BOOT_*` codes | **Automated-only** — `vm_boot_identity.rs` restore/sidecar tests and `process.rs` fresh-restore tests cover valid roundtrip, `BOOT_SNAPSHOT_MISMATCH`, `BOOT_PAYLOAD_MISMATCH`, `BOOT_IDENTITY_MISSING`/`INVALID`/`MISMATCH`, marker/staging/spawn/teardown; live path stopped at BFF power gate. |
| Restore refuses missing/invalid/mismatched destination boot identity and does not fall back to firmware | **Not live-proven** — all 10 refusal calls rejected at BFF gate; no Core error code or mutation validation observed. |
| Migration target resolves and verifies the same boot artifacts before accepting execution; missing artifact is precondition, never firmware fallback | **Automated-only / unproven live** — `chv-boot-artifacts` tests cover missing set/object, digest/size tamper, architecture mismatch, confinement/TOCTOU-style checks; `resolve_definition_boot_v1_failures_are_typed_and_never_fallback` covers runtime typed `BOOT_*`/no-fallback; CP destination-definition tests cover incomplete/invalid v1 identity with `BOOT_ARTIFACT_SET_MISSING`/`BOOT_ARTIFACT_UNAVAILABLE`; no live migration target. |
| Typed migration preflight refusal for wrong/malformed/unresolved destination architecture | **Automated-only** — CP shared preflight tests cover `MIGRATION_ARCHITECTURE_MISMATCH`, `MIGRATION_BOOT_IDENTITY_INVALID`, and `MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED`; node re-home preflight tests cover the structured refusal; no live CP migration admission. |
| Multi-node artifact availability / destination digest-mismatch refusal | **Unproven live / not exercised** — single-node deployment (`qual-node-1` only); no multi-node store/distribution; destination runtime digest-mismatch refusal test exists at store/runtime unit level, but no live multi-node migration or live migration-target digest-mismatch refusal was run. |
| Cross-host direct-kernel migration | **Blocked / not attempted live** — see below. |

### Cross-host migration blocker and non-attempt

This bounded single-node deployment had only `qual-node-1`, so no cross-host
target existed. More importantly, the merged Wave 6 L2 qualification
([`migration-memory-stream-tls-qualification-1246.md`](migration-memory-stream-tls-qualification-1246.md))
already established that with production-default pinned CH v53.0 seccomp,
TLS migration's `migration-worker` is killed by `SIGSYS` (signal 31, x86_64
syscall 2 `open`), source VMM exits before ClientHello, and destination receive
fails; that evidence was adapter-level, not full-stack. ADR-056 §1/§6 requires
native mTLS for every `tcp:` memory stream and forbids any plaintext fallback
or omitting `tls_dir`; `--seccomp false` is explicitly diagnostic-only and
does not qualify production behavior. This run did not use `--seccomp false`,
fall back to plaintext TCP, or attempt migration; cross-host direct-kernel
migration remains unqualified and blocked on both the CH v53 default-seccomp
TLS defect and the absent second node. No live self-migration refusal was
recorded because the scenario exited before its migration-refusal section.

### Automated test references (not live evidence)

The following existing tests document the intended typed fail-closed paths;
none of them substitutes for a live qualification run:

- `crates/chv-boot-artifacts/src/lib.rs`: `resolve_boot_set_requires_same_verified_pair`,
  `missing_set_and_architecture_mismatch_are_typed`,
  `corrupt_size_mismatch_and_invalid_cache_fail_closed`,
  `symlink_escape_rejected`, symlinked/tampered/oversized manifest refusals.
- `crates/chv-agent-runtime-ch/src/core_runtime.rs`:
  `resolve_definition_boot_v1_resolves_verified_artifacts_without_host_paths`,
  `resolve_definition_boot_v1_failures_are_typed_and_never_fallback`.
- `crates/chv-agent-runtime-ch/src/vm_boot_identity.rs`:
  `validate_restore_boot_contract_rejects_snapshot_mismatch_and_accepts_valid_roundtrip`,
  `read_boot_identity_missing_and_invalid_shapes_fail_closed`,
  `validate_persisted_boot_identity_requires_sidecar_for_managed_payload`,
  `validate_persisted_boot_identity_roundtrips_direct_kernel_and_firmware`,
  `reconcile_received_vm_config_rewrites_destination_paths_and_rejects_mismatches`,
  `reconcile_received_vm_config_cross_node_missing_sidecar_fails_closed`.
- `crates/chv-agent-runtime-ch/src/process.rs`:
  `restore_snapshot_fresh_spawns_restores_paused_and_registers_owned_child`,
  `restore_snapshot_fresh_failure_tears_down_child_socket_and_pidfile`,
  `restore_snapshot_fresh_rejects_unconfined_paths_before_spawn`,
  `start_vm_resumes_restored_paused_live_vmm_and_clears_marker`,
  `start_vm_resuming_live_revalidates_tampered_marker_snapshot`,
  `adopt_received_vm_reconciles_destination_boot_identity_and_preserves_standby_on_mismatch`.
- `crates/chv-controlplane-service/src/migration_shared.rs`:
  `shared_preflight_refuses_v1_boot_architecture_mismatch` (also covers
  `MIGRATION_ARCHITECTURE_MISMATCH`, `MIGRATION_BOOT_IDENTITY_INVALID`, and
  `MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED`); destination-definition tests in
  `migration_core.rs`
  (`core_destination_definition_refuses_incomplete_or_invalid_v1_boot_identity`);
  `migration_boot_identity.rs` / `node_rehome_preflight.rs` structured
  identity/architecture refusal coverage.
- `crates/chv-webui-bff/src/handlers/snapshots.rs`:
  `artifact_path_rejects_parent_dir_components`,
  `artifact_path_rejects_paths_outside_the_vm_snapshot_directory`,
  `restore_artifact_path_rejects_unsafe_paths`,
  `snapshot_includes_memory_tracks_live_observed_state_and_precedence`,
  `dispatch_failure_classification_splits_rejection_from_ambiguity`,
  `definite_rejection_removes_the_creating_row`,
  `ambiguous_dispatch_failure_keeps_the_row_as_failed`.

## Non-claims and why `#1253` remains open

- This run does **not** qualify snapshot creation, snapshot/restore, restore
  refusal codes, resume-from-restore, migration, multi-node artifact
  availability, or any new boot mode/image family. It proves only full-stack
  direct-kernel boot/identity persistence and guest continuity under failed
  snapshot attempts on this host/profile.
- The snapshot destination-directory defect and stale BFF `creating` rows are
  recorded as observed candidate issues; no fix or workaround was applied in
  this evidence-only commit. Re-running qualification requires a disclosed
  follow-up implementation fix (with regression tests) and a passing full-stack
  re-run.
- The restore BFF gate refusal prevented Core validation; the run does not
  prove Core restore behavior, and the cold respawn after the failed restore
  is not restore/resume evidence.
- The L2 seccomp blocker is referenced as merged evidence, not re-proven here;
  `--seccomp false` runs are not production qualification and were not used.
- Direct-kernel v1 remains Linux-only and unqualified; firmware remains the
  default boot mode. Issue `#1253` stays open and direct-kernel remains
  **CODE-SUPPORTED, UNQUALIFIED**. No capability token was enabled or disabled.
- High-risk disclosure: snapshot/restore and cross-host migration are
  high-risk paths (data-loss, lifecycle authority, isolation). This evidence
  lane modified no production code, migration, proto/API, CLI/UI, or security
  configuration; the host system CHV stack was restored after the bounded run.
