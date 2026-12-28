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

---

# Wave 7 Lane L2b addendum (2026-12-28): direct-kernel snapshot/restore re-qualification

**Date:** 2026-12-28
**Verdict:** **NOT QUALIFIED / BLOCKED at `RestoreSnapshot` dispatch by a
confirmed live product defect.** On candidate
`79e5b8792cd28ed3602a788e1c6c133b895a9d67`, the full-stack direct-kernel
snapshot path is now **live-proven**: the primary snapshot and all ten refusal
snapshots were created through `chvctl -> BFF -> CP -> agent -> nwd` with
terminal `SnapshotVm` tasks `Succeeded`, BFF `vm_snapshots` rows `ready`, exact
confined `config.json`/`memory-ranges`/`state.json` artifact sets, unchanged
persisted boot/config/sidecar/store bundle, and uninterrupted same-guest
execution. However, every one of the eleven live `RestoreSnapshot` calls (the
primary restore plus all ten refusal cases) remained `RetryPending` with no
typed `Failed` status or error code. The restore dispatch reaches the agent
Core `restore_snapshot` handler but is rejected **before journaling and before
snapshot/boot validation** by a generation-accounting mismatch, then the CP
swallows the rejection into non-terminal Core-execution observation polling.
Consequently the live restore refusal matrix did not produce typed Core
`BOOT_*` codes and successful restore/resume is **unproven**; the post-timeout
`chvctl vm start` was a cold respawn with a new CH PID and new guest boot ID,
not restore-resume. Cross-host migration remains **BLOCKED** on `#1246`
(production-default CH v53 seccomp TLS defect) and the absence of a second
node. Per the lane rule, the run was stopped after confirming this defect and
no production code was changed. Issue `#1253` stays open and direct-kernel
remains **CODE-SUPPORTED, UNQUALIFIED**.

**Scope disclosure:** This was a docs/evidence-only lane on branch
`evidence/1253-snapshot-restore-requal` in worktree
`/tmp/opencode/chv-1253-snap-requal`.
**Qualification candidate/baseline:** `79e5b8792cd28ed3602a788e1c6c133b895a9d67`
(`origin/main` merge PR `#1302`, includes the merged L2 fixes). The staged
release binaries and all live run artifacts in this addendum were produced
against this candidate commit.
**Evidence commits:** original evidence addendum commit
`8ac46c64088bfb32e8ac49a71ed63bd5a4f7d21c`; signed branch merge commit
`e168efa8352345b60b2e7382443c8391c03ca099` integrates
`origin/main@50fd56eb47a7069f5b2b261319c66e8485988c9d` as its second parent
(docs-only evidence merges `#1303`/`#1304`); later clarifications live in
follow-up signed
commit(s) on this branch. Those integration/clarification commits are
docs/evidence-only, occurred after the candidate baseline, and do not change
the candidate binaries, the live run, or this qualification result.
It changed no production code, migrations, proto/generated files, CLI/UI,
capability token, or release configuration, and committed no harness. The
harness and live qualification roots were external under
`/tmp/opencode/qual-1253-requal-*` and are preserved there; the failed
deployment was preserved for post-mortem at
`/tmp/opencode/qual-1253-requal-root/deployments/chv-qual-failed-chv-qual-rc2mWc`.
The pre-existing host system CHV services, lab Cloud Hypervisor nodes, host
network listeners, and host `/run/chv/nwd` / `/var/lib/chv/nwd` state were not
stopped, restarted, or mutated; see host isolation and guard evidence below.

## Environment, run provenance, and host safety

| Item | Value |
|------|-------|
| Qualification candidate/baseline commit | `79e5b8792cd28ed3602a788e1c6c133b895a9d67` (`origin/main` merge `#1302`); branch `evidence/1253-snapshot-restore-requal`; live binaries and run artifacts produced against this commit |
| Evidence addendum commit | `8ac46c64088bfb32e8ac49a71ed63bd5a4f7d21c`; later signed branch merge commit `e168efa8352345b60b2e7382443c8391c03ca099` integrated `origin/main@50fd56eb47a7069f5b2b261319c66e8485988c9d` as its second parent (docs-only `#1303`/`#1304` evidence merges), plus any follow-up docs/evidence-only clarification commit(s) on this branch; none changes the candidate or qualification result |
| Release binaries staged in isolated qualification root | `chv-controlplane` `e80a034149ef9936fc49b4e83d9426eee930f931c2b4800a7f7982c701bedebd`; `chv-agent` `efd7ecaf20946db442285f39bdb2a69b3f621869c9a83bfbb545d346ed488845`; `chv-stord` `6f8ed072a1c06986db09fb338d671000e169a0be8631edaf0082501afc0d49cf`; `chv-nwd` `0031bcd1cd22579a947ca49e1ecacf5ed867dc9e7fde0c63147e9b6287aefcc0`; `chvctl` `bbfa402256928889a64143efe3a681a06a45a33b76f6664fb436ab0e359b5634` |
| Host vs guest kernel | Host `6.8.0-155-generic`; nested guest / managed kernel `6.8.0-147-generic` (`x86_64`) |
| Hypervisor | `/usr/local/bin/cloud-hypervisor`, `cloud-hypervisor v53.0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`, `/dev/kvm` present |
| VM / node | VM `5de18ef5f6fdb1044620084805ef26b3` (`qual-direct-1253`), node `qual-node-1`, platform UUID `7e0ed5f1-2fab-4e52-85a5-40173b055da0` |
| Boot artifacts | Boot-set digest `sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`; kernel object `41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f` (15,083,912 bytes); initramfs object `bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186` (30,707,872 bytes); staged firmware `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`; cmdline `console=ttyS0 root=/dev/vda1 rw` |
| Initial guest boot | CH PID `2169`; guest boot_id `40c641af-0bb8-4ba4-9494-69455ebf945f`; direct-kernel banner `Linux version 6.8.0-147-generic`, marker and heartbeats present |
| Isolated execution | `unshare --mount --propagation private --net --pid --fork --mount-proc` namespace with fresh private netns loopback and bind-mounted isolated `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, and read-only images; fixed deploy loopback ports 8080/8443/8444/9100-9103 existed only in the private netns; real `chv-nwd` ran inside it |
| Wrapper / scenario interval (UTC) | Wrapper `2026-12-27T22:28:44Z` to `2026-12-28T01:24:19Z`; scenario export finished `2026-12-28T01:24:13Z`; deploy rc `1` |
| Scenario result | `scenario_rc=1`, `qual_errors=54`, `qual_warnings=0` in archived `result.txt`; live log contains 546 `[QUAL][PASS]` and 56 `[QUAL][FAIL]` lines (the extra two vs `qual_errors=54` are the scenario non-zero wrapper line and expected preserved-deployment teardown line) |
| Live run log / metadata | `/tmp/opencode/qual-1253-requal-live-run.log` sha256 `8d3e7dfe5d786cc776ce20f853ad8279e5109ce477f89abdb94869ae96551376`; `/tmp/opencode/qual-1253-requal-wrapper-meta.txt` sha256 `4e1516c45545588304d8ae7e9231d9c67d54f074b1122cd6d592ad4444bf3a5c` |
| Archived evidence | `/tmp/opencode/qual-1253-requal-harness/artifacts/run-20261227T222907Z/` (about 55 MiB; DB snapshots, logs, console captures, snapshot/refusal/restore artifacts, harness copies) |
| Preserved failed deployment | `/tmp/opencode/qual-1253-requal-root/deployments/chv-qual-failed-chv-qual-rc2mWc/` (agent `core.db`, CP `controlplane.db`, logs/certs/configs; teardown passed all residue checks except expected preservation of this directory) |

**Host safety.** The host had active systemd services `chv-controlplane`
(PID `3566934`), `chv-agent` (PID `3567059`), `chv-stord` (PID `3566943`),
`chv-nwd` (PID `3566941`), and pre-existing unrelated lab Cloud Hypervisor
nodes PIDs `1426518`, `1426521`, `1426525`. A host guard capture was taken
before the run (`/tmp/opencode/qual-1253-requal-host-guard-before.txt`, sha256
`90b599001ab46f572db69601c2dee4faab0ae63b808d237fe3812c32dd6f7eed`,
`2026-12-27T22:27:17Z`) and after teardown
(`/tmp/opencode/qual-1253-requal-host-guard-after.txt`, sha256
`053cd8d56fd8a5fba3cf8fb3ed4117f46bcadd0eaf0b319b1cdcb6606c670ba5`,
`2026-12-28T01:25:30Z`). The only difference is the `captured_utc` line;
excluding that line `diff -u` returns rc 0 across all 163 lines. Both captures
show the same four service PIDs, start times, executable hashes, and active
state; the same three lab PIDs alive with the same start times/cmdlines; the
same host listeners; and identical hashes/state under `/run/chv/nwd` and
`/var/lib/chv/nwd`. Thus host CHV services and lab nodes were untouched and
still active/running after the run; no qualification `cloud-hypervisor`
process leaked (only the three pre-existing lab nodes remain on the host).

## Qualification command provenance

The archived wrapper script is
`/tmp/opencode/qual-1253-requal-run.sh` (sha256
`4be195484771b1cd778a46d413f4c9c71fe0a9418a38af214af16acfb072b1f2`) and the
in-namespace launcher is `/tmp/opencode/qual-1253-requal-launch.sh` (sha256
`3846bd11fb541d58c65e71983495d23160f70f87571084e8fafbc7fd300cd91d`). The
wrapper staged the five candidate release binaries into the isolated root,
recorded the wrapper metadata (matching `worktree_head=79e5b879...`,
`branch=evidence/1253-snapshot-restore-requal`, binary hashes, and
`deploy_rc=1` in `/tmp/opencode/qual-1253-requal-wrapper-meta.txt`), and ran
`unshare` with the launcher and `deploy.sh --exec` as follows (exact relevant
commands from the archived wrapper script, with its variable assignments):

```bash
WORKTREE=/tmp/opencode/chv-1253-snap-requal
HARNESS=/tmp/opencode/qual-1253-requal-harness
ROOT=/tmp/opencode/qual-1253-requal-root
RUN=/tmp/opencode/qual-1253-requal-run
LAUNCH=/tmp/opencode/qual-1253-requal-launch.sh
LOG=/tmp/opencode/qual-1253-requal-live-run.log
cd "$WORKTREE"

# Stage release binaries from the current worktree build.
for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
    install -m 0755 -o root -g root "/tmp/opencode/qual-1253-requal-target/release/${b}" "$ROOT/bin/${b}"
done
printf '%s\n' "$(git rev-parse HEAD)" > "$ROOT/bin/CANDIDATE_SHA"
chown root:root "$ROOT/bin/CANDIDATE_SHA"
chmod 0644 "$ROOT/bin/CANDIDATE_SHA"

{
  echo "wrapper_started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "worktree_head=$(git rev-parse HEAD)"
  echo "branch=$(git rev-parse --abbrev-ref HEAD)"
  for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
      sha256sum "$ROOT/bin/${b}"
  done
} > /tmp/opencode/qual-1253-requal-wrapper-meta.txt

set +e
GUEST_IMAGE=noble-server-cloudimg-amd64.img \
QUAL_REPO="$WORKTREE" \
unshare --mount --propagation private --net --pid --fork --mount-proc \
  "$LAUNCH" bash -c "cd '$WORKTREE' && exec bash scripts/integration/qual/deploy.sh --binary-dir /var/lib/chv-qual/bin --exec '$HARNESS/snapshot-migration.sh'" \
  > "$LOG" 2>&1
rc=$?
set -e
{
  echo "wrapper_finished_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "deploy_rc=$rc"
} >> /tmp/opencode/qual-1253-requal-wrapper-meta.txt
echo "deploy_rc=$rc log=$LOG"
exit "$rc"
```

Inside the private namespace, `/tmp/opencode/qual-1253-requal-launch.sh`
performed the mount isolation and loopback setup before `exec`ing the
`bash -c` deploy command above:

```bash
#!/usr/bin/env bash
set -euo pipefail
# Runs inside a private mount+net+pid namespace created by the wrapper.
# Bind-mount isolated qualification roots so fixed deploy.sh paths and ports
# cannot touch the host CHV deployment.
mount --bind /var/lib/chv-qual/images /tmp/opencode/qual-1253-requal-root/images
mount -o remount,bind,ro /tmp/opencode/qual-1253-requal-root/images
mount --bind /tmp/opencode/qual-1253-requal-run /run
mount --bind /tmp/opencode/qual-1253-requal-varlibchv /var/lib/chv
mount --rbind /tmp/opencode/qual-1253-requal-root /var/lib/chv-qual
ip link set lo up
exec "$@"
```

The resulting live log (`/tmp/opencode/qual-1253-requal-live-run.log`, sha256
`8d3e7dfe5d786cc776ce20f853ad8279e5109ce477f89abdb94869ae96551376`) begins
with the candidate SHA and runs `deploy.sh` plus
`/tmp/opencode/qual-1253-requal-harness/snapshot-migration.sh`
(harness copies archived under `harness/` with the hashes in the evidence-hash
table below). No additional host setup or deployment commands were run by the
wrapper.

## Live snapshot creation: PASS

The direct-kernel VM was created, imported/prepared, and booted live with real
`chv-nwd` networking and pinned CH v53.0. The primary snapshot and all ten
refusal snapshots were then created live while the VM was Running. Every one of
the eleven `SnapshotVm` operations reached terminal `Succeeded` with empty
error code; every BFF `vm_snapshots` row reached terminal `ready` with
`operation_id` equal to the accepted task ID, `dispatch_correlation_id` equal
to the confined snapshot path, and empty error fields. Each snapshot directory
contained exactly the three expected artifacts (`config.json`, `state.json`,
`memory-ranges`) under the confined path
`/var/lib/chv-qual/deployments/chv-qual-rc2mWc/agent/vms/5de18ef5f6fdb1044620084805ef26b3/snapshots/<snapshot_id>`.

| Snapshot name | Snapshot ID | `SnapshotVm` task ID |
|---------------|-------------|----------------------|
| `l3b-primary` | `3c0514b4c3d03e4ca100a7bc90faf758` | `SnapshotVm-003abad09be4dcb8834c546f69827cf9` |
| `l3b-refusal-missing_snapshot_artifact` | `c2c73ac824ab5094b6bfe880846a7d9d` | `SnapshotVm-64b6f7b516d27d721a11acccfca8f147` |
| `l3b-refusal-boot_snapshot_mismatch` | `3f63eab73c460bbe882b8cce3f0c22fc` | `SnapshotVm-ee278aa9a25b56fe7d57f22651f7acd0` |
| `l3b-refusal-identity_missing` | `48f8391dd9023357c33ed19a50a1c4f1` | `SnapshotVm-27eb185cd03e109346fcdb033bf1e218` |
| `l3b-refusal-identity_invalid` | `073506abe6c278d5faf64bce8c6c5c28` | `SnapshotVm-c824f0db87bc05e82db5d720caea11ed` |
| `l3b-refusal-identity_mismatch` | `4c3a77042141d2ed4b266024c649e89b` | `SnapshotVm-a1b83f6c754a7386d33b4f80db56c03d` |
| `l3b-refusal-payload_mismatch` | `06df54a6d56b2cda10b5ae21d88d3cb9` | `SnapshotVm-8de1902abe14464e83ab39575f8c0f9e` |
| `l3b-refusal-boot_set_missing` | `94f3fe826ad448a455e0985900632d32` | `SnapshotVm-33d9476dfd68872f7dfda901379dd550` |
| `l3b-refusal-manifest_digest_mismatch` | `c6bf944fdc6d4c0cf6f8a4c66dc2c744` | `SnapshotVm-095d001ef723649c801230c2ea4e2447` |
| `l3b-refusal-object_missing` | `7be6e2f7007ed67f14fa62b84130e28d` | `SnapshotVm-90f83cdcd40827ff372826c721e140b1` |
| `l3b-refusal-object_digest_mismatch` | `d09e116c9d50166c98633dc549a8ced7` | `SnapshotVm-36cae78d06beda3d99c312a01a288368` |

Primary snapshot exact artifacts (also unchanged across all refusal cases):

| Artifact | Size | SHA-256 |
|----------|------|---------|
| `config.json` | 2,447 bytes | `5cc5174168606c35dbc5f080bc98b4dab3321f7c30ef1b1dc606801f3e5a5177` |
| `state.json` | 74,458 bytes | `79149949c02012a89e9fdd1cf31415ffb5ecffc3ddf1f71a97e3dcd469aab4a7` |
| `memory-ranges` | 1,073,741,824 bytes | `a0bc342309b692e632a240f850b7633ff8903a0c9d936c2f4a9a5e1b7f54f2f7` |

Persisted boot/config/sidecar/store bytes matched the baseline before
snapshotting, after snapshot creation, after StopVm, and after all refusal
cases: `vm-config.json` sha256
`226a7b10e859753f12df9211cf5d1a8e68585f0c8968bec174e467e8b073b71d`,
`vm-boot-identity.json` sha256
`d0e786f39c1a0bd8e35d1a1c4c25f707a4eee062b0226143aecd571965b11ced`,
boot-set manifest sha256
`7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`,
kernel object sha256
`41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`,
initramfs object sha256
`bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186`,
firmware object sha256
`dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`.
The verified persisted state remained `mode=direct_kernel`,
`boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`,
kernel release `6.8.0-147-generic`, cmdline
`console=ttyS0 root=/dev/vda1 rw`, platform UUID
`7e0ed5f1-2fab-4e52-85a5-40173b055da0`, with firmware digest empty. Snapshot
creation kept the same CH PID `2169`, exactly one scoped CH process, the same
guest boot_id `40c641af-0bb8-4ba4-9494-69455ebf945f`, and resumed guest
heartbeats (1 -> 34, same boot_id) after snapshotting. StopVm
(`StopVm-e5f44f1a39c637acae7cb67582e43156`) then reached `Succeeded`; the VM
was explicitly observed `Stopped`, the scoped CH process was reaped, and no
restore marker or staging existed.

## Live restore refusal matrix: mutation hygiene PASS, typed Core refusals NOT PROVEN

All ten planned refusal cases were exercised live against the stopped VM with
a non-vacuous mutation applied, the restore dispatched, the refusal task
observed, the mutation restored with exact-byte verification, and persisted
bundle/snapshot artifacts rechecked. Every case retained `VM Stopped` (including
explicit observed state), produced no restore marker, left restore staging at
0, spawned no scoped CH process, left the persisted config/sidecar/store bundle
unchanged and equal to baseline, and restored all snapshot artifact
hashes/metadata exactly to creation state. Final post-refusal verification
confirmed direct-kernel boot mode/digest/kernel/cmdline unchanged with empty
firmware digest (no firmware fallback).

The two snapshot-local mutation targets were proven non-vacuous and
snapshot-local:

- `missing_snapshot_artifact` targeted snapshot
  `c2c73ac824ab5094b6bfe880846a7d9d`'s own
  `.../snapshots/c2c73ac824ab5094b6bfe880846a7d9d/memory-ranges` (existed,
  1,073,741,824 bytes, sha256
  `222e468960612f71545964689c9e4e43e1b0f4225c3e3a8272ae8ba5ce3ed804`;
  removed, then restored byte-exact).
- `boot_snapshot_mismatch` targeted snapshot
  `3f63eab73c460bbe882b8cce3f0c22fc`'s own
  `.../snapshots/3f63eab73c460bbe882b8cce3f0c22fc/config.json` (existed,
  2,447 bytes, sha256
  `5cc5174168606c35dbc5f080bc98b4dab3321f7c30ef1b1dc606801f3e5a5177`;
  mutated to sha256
  `6439b1246bee9ac1ec7d7318eaeb2f251949e43bf8b6815c234ab6e43d2eb289`,
  then restored byte-exact).

The other eight mutations targeted the persisted boot identity/boot-artifact
store (removed `vm-boot-identity.json`; invalid/mismatched/payload-mutated
sidecar; removed manifest; mutated manifest; removed kernel object; mutated
kernel object), were also confirmed non-vacuous (target existed and was removed
or bytes changed), and were restored byte-exact with bundle equality to
baseline. Every case's restored snapshot artifacts matched creation exactly,
and the primary snapshot artifacts remained unchanged across all refusals.

However, **none of the ten refusal restore tasks reached terminal `Failed` or
produced the expected typed Core `BOOT_*` code**:

| Case | Snapshot | Restore task ID | Expected typed code | Observed task status / error_code |
|------|----------|-----------------|---------------------|-----------------------------------|
| `missing_snapshot_artifact` | `c2c73ac824ab5094b6bfe880846a7d9d` | `RestoreSnapshot-b15390b6e818b1859a964b0b6babfa1e` | `INVALID_REQUEST` | `RetryPending` / empty |
| `boot_snapshot_mismatch` | `3f63eab73c460bbe882b8cce3f0c22fc` | `RestoreSnapshot-8b559cf70b3392f980023a3889122bf9` | `BOOT_SNAPSHOT_MISMATCH` | `RetryPending` / empty |
| `identity_missing` | `48f8391dd9023357c33ed19a50a1c4f1` | `RestoreSnapshot-cb42bfa02f85f9c255dfbb056485154f` | `BOOT_IDENTITY_MISSING` | `RetryPending` / empty |
| `identity_invalid` | `073506abe6c278d5faf64bce8c6c5c28` | `RestoreSnapshot-7c7bcc2c7be53d6112a0778f24090c21` | `BOOT_IDENTITY_INVALID` | `RetryPending` / empty |
| `identity_mismatch` | `4c3a77042141d2ed4b266024c649e89b` | `RestoreSnapshot-f7f0d3fa1993e55afd67769a032b039c` | `BOOT_IDENTITY_MISMATCH` | `RetryPending` / empty |
| `payload_mismatch` | `06df54a6d56b2cda10b5ae21d88d3cb9` | `RestoreSnapshot-aa969f9181b4f90268c1224014d49530` | `BOOT_PAYLOAD_MISMATCH` | `RetryPending` / empty |
| `boot_set_missing` | `94f3fe826ad448a455e0985900632d32` | `RestoreSnapshot-177d1deaa8da7bd75c7cb15be212c938` | `BOOT_ARTIFACT_SET_MISSING` | `RetryPending` / empty |
| `manifest_digest_mismatch` | `c6bf944fdc6d4c0cf6f8a4c66dc2c744` | `RestoreSnapshot-5ca5dc6b057f0ebf9e49c37be564d714` | `BOOT_ARTIFACT_DIGEST_MISMATCH` | `RetryPending` / empty |
| `object_missing` | `7be6e2f7007ed67f14fa62b84130e28d` | `RestoreSnapshot-c8609e6388b624c87d5b1e58fe53338b` | `BOOT_ARTIFACT_UNAVAILABLE` | `RetryPending` / empty |
| `object_digest_mismatch` | `d09e116c9d50166c98633dc549a8ced7` | `RestoreSnapshot-dda8695c1ed9961da6f477908e6a8496` | `BOOT_ARTIFACT_DIGEST_MISMATCH` | `RetryPending` / empty |

Each case failed the harness assertions for terminal status `Failed` and typed
`error_code` (both from watch output and task-get). The restore tasks were
accepted by CP and created as Core-managed `RestoreSnapshot` operations, but the
agent rejected the RPC before journaling/Core validation and CP never surfaced
that rejection as `Failed`. The observed "no marker / no staging / no CH / bundle
unchanged" checks in the refusal cases are consistent with a dispatch that never
executed a restore, so they prove mutation restoration and absence of side
effects around that rejected dispatch; they **do not** prove the intended Core
`BOOT_*` refusal behavior.

## Successful restore/resume and heartbeat continuity: NOT PROVEN

The primary restore (`3c0514b4c3d03e4ca100a7bc90faf758`, task
`RestoreSnapshot-a487d329f0dc991bf4416f2b6b353f0a`, requested
`2026-12-28T01:01:25Z`) was accepted by BFF/CP and watched by `chvctl` for
900 s until timeout. It stayed `RetryPending` with null `error_code`,
`finished_unix_ms=null`, and error message
`core-managed operation execution state is unknown after a dispatch error`.
No `restore-marker.json` was ever written; no fresh restored-paused CH process
spawned (scoped CH PID count stayed 0); the VM remained explicitly observed
`Stopped` in BFF after the timeout (`restore-success/vm-get-restored-paused.json`
shows `power_state=Stopped`, `explicit_observed_power_state=Stopped`,
`runtime_status=Stopped`). The harness's later `chvctl vm start` performed a
cold `StartVm` (`StartVm-cfbe370a4724c710c96087f32dd9b131`, `Succeeded`
`2026-12-28T01:19:58Z`) spawning new CH PID `8563` and a new guest boot_id
`d237fb9d-6ce7-4929-8c39-06ab5a1bb802` (new console banner
`Linux version 6.8.0-147-generic`; prior console preserved the old boot_id
`40c641af-0bb8-4ba4-9494-69455ebf945f`). The expected same restored CH process
and post-resume same-pre-snapshot-boot_id heartbeat both timed out/failed.
Several harness `PASS` labels in this section are vacuous absence checks (marker
absent, staging 0, empty restored VMM JSON/argv/PID file, fresh-console counts
0) and the "restore-marker resume" label is inaccurate because no marker ever
existed; none is restore/resume evidence.

## Confirmed live product defect: `RestoreSnapshot` generation mismatch and dispatch-error swallowing

All eleven CP `RestoreSnapshot` operations stuck `RetryPending` with null
`error_code`; all eleven have `expected_generation = 1798410663437`, while
their own `desired_generation` values are later timestamp values; dispatch
attempts reached 684-1045. The first ten carry the degraded polling message
`the node has not reported a terminal outcome for this operation within the
expected window; continuing to poll at a reduced cadence`; the primary row
retains `core-managed operation execution state is unknown after a dispatch
error`. Agent `core.db` contains zero `restore_snapshot` operations and zero
restore events (its operations are only `create_vm` 1, `snapshot_vm` 11,
`stop_vm` 1, `start_vm` 2; its last events before cold start are StopVm success
at sequence 42, then cold StartVm at 43-45), and agent log has zero restore
handler mentions.

The root cause is visible in the candidate code and DB state:

1. CP desired-state generations are millisecond timestamp values allocated by
   `crates/chv-controlplane-store/src/generation.rs` `allocate_generation`
   (`MAX(..., now_ms)`); in the CP DB, `CreateVm` is generation `1`, initial
   `StartVm` is `1798410580770`, the eleven `SnapshotVm` operations use
   timestamp generations, and `StopVm-e5f44f1a39c637acae7cb67582e43156` has
   desired generation `1798410663437`.
2. CP restore admission `crates/chv-controlplane-service/src/lifecycle.rs`
   `restore_snapshot` (line 13378) calls `prepare_core_restore_snapshot` (line
   4511), which validates the caller's `request.expected_generation` against
   the current CP `vm_desired_state.desired_generation`; the accepted
   operations store `expected_generation=1798410663437` (the StopVm desired
   generation) via the `create_operation...` path. At dispatch,
   `crates/chv-controlplane-service/src/orchestrator.rs` lines 6924-6945 reads
   `row.expected_generation` and passes it as the proto
   `RestoreSnapshotRequest.expected_generation`.
3. The agent Core handler `crates/chv-agent-core/src/agent_server.rs`
   `restore_snapshot` (line 9396) resolves
   `legacy_expected_core_version(...)` (line 4773) before journaling; on first
   arrival it reads the Core VM's `resource_version` via
   `authority_vm_version_or_status` (lines 4755-4762). The Core DB shows the
   VM's final `resource_version=4`: `StopVm` request carried
   `expected_vm_version=2` (advancing to 3 after the stop), cold `StartVm`
   carried `expected_vm_version=3` (advancing to 4), and no restore operation
   was ever journaled. Thus during all restore dispatches the resolved Core
   version was 3, and the handler's binding at lines 9463-9472 compares
   `1798410663437` against `3`, returning `Status::invalid_argument`
   (`expected_generation ... does not match the resolved expected Core VM
   version ...`) before the journal/adapt/runtime restore validation at line
   9473. This is a CP desired-generation vs Core resource-version namespace
   mismatch, not a snapshot payload problem.
4. In `crates/chv-controlplane-service/src/orchestrator.rs`, the dispatch ack
   error path lines 9902-9939 classifies Core-managed rows via
   `is_core_managed_restore_snapshot_row` (line 802) and, for any error other
   than `Unimplemented`/`StaleGenerationRefused`, replaces it with the generic
   `core-managed operation execution state is unknown after a dispatch error`
   message and routes it to `poll_core_operation_execution` without logging the
   underlying `InvalidArgument`. Because the agent never journaled an operation
   to poll, CP loops `RetryPending` indefinitely (degrading to reduced cadence)
   and `chvctl` watches timeout.

This defect simultaneously blocks the live `BOOT_*` refusal matrix (the handler
rejects before snapshot/boot validation) and successful restore/resume. Per the
lane rule, the qualification run was stopped after confirming the defect; no
production code was modified. Re-qualification requires a follow-up
implementation fix (with regression tests) that aligns the restore expectation
across CP desired-generation and Core resource-version accounting and surfaces
definite dispatch rejections as typed terminal failures rather than perpetual
Core-execution observation. The preserved deployment and archived DBs/logs are
available for that work.

## Cross-host migration: BLOCKED (not attempted)

Cross-host migration was not attempted and remains **BLOCKED / UNQUALIFIED**.
The deployment has only one node (`qual-node-1`), with no second node or
multi-node artifact distribution. In addition, the production-default CH v53.0
seccomp TLS migration defect tracked by `#1246` remains unfixed by L1 PR
`#1301` (merged as `846e94db`, prior to this candidate `79e5b879`; it is
feasibility/guard work only). ADR-056 requires native mTLS for every `tcp:`
memory stream and forbids plaintext fallback; this run did not use plaintext
fallback, `--seccomp false`, `log`, or `errno`, and did not re-prove `#1246`
locally. Cross-host migration stays unqualified on both the `#1246` blocker and
the missing second node/distribution.

## L2b requirement matrix

| L2b requirement | Result |
|-----------------|--------|
| Live snapshot create task terminal `Succeeded`, row terminal `ready`, exact `config.json`/`memory-ranges`/`state.json` under confined path | **PASS** — all 11 live snapshots (primary + 10 refusal snapshots) satisfied this. |
| Persisted boot identity/config/sidecar/boot set manifest/kernel/initramfs/firmware/cmdline/platform identity preserved | **PASS** — baseline hashes and verified fields unchanged through snapshot creation, stop, and all refusal cases. |
| Live restore refusal matrix reaches Core validation and yields typed `BOOT_*` codes | **FAIL / NOT PROVEN** — all 10 restore tasks stayed `RetryPending`, error_code empty; rejected in pre-journal generation binding, never reached snapshot/boot validation. |
| Snapshot-local mutations non-vacuous | **PASS** — both snapshot-local cases (`missing_snapshot_artifact` memory-ranges removal, `boot_snapshot_mismatch` config mutation) targeted and changed the intended snapshot's artifact and restored byte-exact; all other mutation manifests also non-vacuous and restored byte-exact. |
| No restore marker/staging/spawn and bundle unchanged after refusals | **Observed but not proof of Core refusal** — checks passed, but dispatch never journaled/executed a restore; no typed refusal occurred. |
| Successful restore/resume: restored-paused CH spawn, durable marker, same guest boot identity/heartbeat continuity, marker cleared | **FAIL / NOT PROVEN** — primary restore timed out `RetryPending`; no marker/spawn; later `chvctl vm start` was a cold respawn (new CH PID `8563`, new boot_id `d237fb9d-6ce7-4929-8c39-06ab5a1bb802`); same-boot-id heartbeat failed; marker-absent checks vacuous. |
| Cross-host migration leg | **BLOCKED** — `#1246` production-default seccomp TLS defect (PR `#1301` feasibility/guard only) and no second node/distribution; not attempted, no plaintext/seccomp bypass. |
| `#1253` status / qualification claim | **Remains open; NOT QUALIFIED.** Direct-kernel remains **CODE-SUPPORTED, UNQUALIFIED**; no full qualification claim is made. |

## Archived evidence hashes

All paths below are relative to
`/tmp/opencode/qual-1253-requal-harness/artifacts/run-20261227T222907Z/`
unless absolute. SHA-256 values:

| Evidence file | SHA-256 |
|---------------|---------|
| `result.txt` | `4221edcab6deb1bf8d821383c44fa1aa62300f9c39816f18f307cc58aa873cfb` |
| `logs/agent.log` | `af11580deeb767d44daf4ddef965406c585cefc00aff5e28da87390d3c403dfe` |
| `logs/controlplane.log` | `3047b9f9c73d549ec7375ef24e11455452acca39c8f46ede71d5d409b3a6f5fd` |
| `logs/nwd.log` | `c2a0c1d79bb331a454dec764986779a79ad5978be82ccd46d14f18494ed5f758` |
| `logs/stord.log` | `aebbe956e7bdf516258a75122c72d54a055c0dc520a763d122a368702bb48209` |
| `db/operations.txt` | `6395c7f9b4151c85452eff3f997f5d8849a2a674890a93423cca35cd2acdd0aa` |
| `db/vm-snapshots-rows.txt` | `6e930978932959fce7d9894982e0971ee70b816343e72204cde1a7ade1936914` |
| `db/controlplane.db` | `47452f9308619ca07d58561720a662a4a58ce695e36c696a8069039c103ac559` |
| `db/core.db` | `6fbaa1a4a4812367c69f629da67a0b0863e8326fa59e9d473c4a6f95cfe2ddbd` |
| `direct/persisted-bundle-baseline.txt` | `85a8a7b3faf97ed333f64801f68b65c44a0cd90bf565590897007be487070c84` |
| `direct/snapshot-list.json` | `7f96eb8f25126b9a2fa99ad20f3fa4a65001486b06a1f9d8305ca76b6d23bf92` |
| `direct/vm-get-initial.json` | `e04a4a390a81a1475c5271c42b5eb180323a913148fb69856e9e0af3c27092fa` |
| `direct/boot-set-manifest.json` | `7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| `snapshot-ops/primary/artifacts-after-ready.txt` | `071c755a343ce733a954aef37f9592c8b4ca19a0078144a300c4e6f312910d61` |
| `states/direct-initial.verify.txt` | `2d00429d759f624c7e6c09aab3632401372e11aa5f6584bdfd291ee1e8ecd50a` |
| `states/after-snapshots.verify.txt` | `8437df356140292170ccc240eec65acbf53da8fcf75384e6984634d248efad2d` |
| `states/stopped-before-refusals.verify.txt` | `8437df356140292170ccc240eec65acbf53da8fcf75384e6984634d248efad2d` |
| `states/after-all-refusals-stopped.verify.txt` | `8437df356140292170ccc240eec65acbf53da8fcf75384e6984634d248efad2d` |
| `states/restored-paused.verify.txt` | `8437df356140292170ccc240eec65acbf53da8fcf75384e6984634d248efad2d` |
| `stop/vm-get-stopped-observed.json` | `e7c2a383ac7cda644b628b9ff950d404f971b82525979a8fa9f1f5c4c5ad5871` |
| `console/direct-initial.console.log` | `a24ac44b861d6afde12ab4fea9b8fbf53a0838c4e8bd00b5b5497afa6be69462` |
| `console/after-snapshots.console.log` | `fe8c24f3d5ebaa3f57d84a1d37fa9f2b92199830721722a7447db7976817e0fd` |
| `console/restored-failed-heartbeat.console.log` | `48a95b3182a072aa59ec39c4618c0d15e843381537ae325e81a79940987e6985` |
| `restore-success/primary-artifacts-before-restore.txt` | `071c755a343ce733a954aef37f9592c8b4ca19a0078144a300c4e6f312910d61` |
| `restore-success/task-get.json` | `0dd75a02200371855fe73ff9f9287ec56db00336deb55ea02e73969fc1a3e52f` |
| `restore-success/restore-cli.json` | `2459e0386cd1b48aa20c260058424ad92f842e1878472ff9dcc1d6cf332e425d` |
| `restore-success/restore-cli.stderr` | `4ae0d69c028c0e58c9f4b889f7b0385d81344f7cdcc771ad14fbec8ebe874404` |
| `restore-refusals/missing_snapshot_artifact/mutation-manifest.json` | `6889e1ac25deb6a75ec8f118a1c29cc189efbeaea02ca9a92098e91ab26a8016` |
| `restore-refusals/boot_snapshot_mismatch/mutation-manifest.json` | `7b4c535488d8eb491f62f8ec92d20ea2c0cea6b663ec4a8c5b8b2c26582037dd` |
| `harness/snapshot-migration.sh` | `cfe2ae8df0ed0834ad081b9661fcbec3a09ac2579f2ed88124baebcd55637c92` |
| `harness/mutate_case.py` | `d7a63b1a1bdd0c9ee3e69834422e7edf0eb460e9e72234ab3fd488e313d76ef6` |
| `harness/verify_state.py` | `d9a64a6802b05c3657496cdeb6b5de1a99d49bacbab1a174b60af9b7c992df54` |
| `harness/marker-user-data.yaml` | `183257354d5d0b7389d93ee3e7a6eb66d70c1ee301a9b835e339153097095c95` |
| `/tmp/opencode/qual-1253-requal-live-run.log` | `8d3e7dfe5d786cc776ce20f853ad8279e5109ce477f89abdb94869ae96551376` |
| `/tmp/opencode/qual-1253-requal-wrapper-meta.txt` | `4e1516c45545588304d8ae7e9231d9c67d54f074b1122cd6d592ad4444bf3a5c` |
| `/tmp/opencode/qual-1253-requal-host-guard-before.txt` | `90b599001ab46f572db69601c2dee4faab0ae63b808d237fe3812c32dd6f7eed` |
| `/tmp/opencode/qual-1253-requal-host-guard-after.txt` | `053cd8d56fd8a5fba3cf8fb3ed4117f46bcadd0eaf0b319b1cdcb6606c670ba5` |
| `/tmp/opencode/qual-1253-requal-host-guard.sh` | `b3dcbb68794afb3e479035f0c10d806c58396944a37c834a85cd459115f9d2a0` |
| `/tmp/opencode/qual-1253-requal-launch.sh` | `3846bd11fb541d58c65e71983495d23160f70f87571084e8fafbc7fd300cd91d` |
| `/tmp/opencode/qual-1253-requal-run.sh` | `4be195484771b1cd778a46d413f4c9c71fe0a9418a38af214af16acfb072b1f2` |

## Non-claims and handoff

- This addendum **does not** qualify full direct-kernel snapshot/restore. It
  live-proves snapshot creation (task/row/artifacts/bundle preservation) and
  non-vacuous refusal mutation application/restoration, and confirms a live
  `RestoreSnapshot` generation-accounting plus dispatch-error-swallowing defect.
- Typed Core `BOOT_*` restore refusal codes, no-fallback refusal behavior
  through Core validation, durable restore markers, restored-paused CH spawn,
  same-boot-id resume/heartbeat continuity, and marker clearing remain
  **unproven live** in this Wave 7 run (existing automated tests remain test
  coverage only; the Wave 6 addendum above is historical).
- Cross-host migration remains unqualified/blocked (`#1246`, no second node);
  no plaintext TCP fallback, `--seccomp false`, `log`, or `errno` was used.
- No production code, migration, proto/API, CLI/UI, capability token, or
  release configuration was changed in this evidence lane. The confirmed
  defect is recorded for a separate follow-up fix and full-stack re-run before
  any qualification claim. Issue `#1253` stays open and direct-kernel remains
  **CODE-SUPPORTED, UNQUALIFIED**; firmware remains the default boot mode.
- High-risk disclosure: snapshot/restore and cross-host migration are
  high-risk paths (data-loss, lifecycle authority, isolation). The isolated
  namespace and before/after host guard show the host CHV stack and unrelated
  lab nodes were not stopped, mutated, or restarted.

# Wave 8 Lane L1 addendum (2026-12-28): direct-kernel snapshot/restore re-qualification on current main

**Date:** 2026-12-28 (live run `2026-12-28T10:37:07Z` to
`2026-12-28T11:20:04Z`)
**Verdict:** **NOT QUALIFIED / BLOCKED at `RestoreSnapshot` dispatch by the
same confirmed live product defect.** On current-main candidate
`d9e2f1cf01d8741a9969621959cf1016a4216917` (merge PR `#1305`), this Wave 8
Lane L1 run independently reproduced the Wave 7 result. The full-stack
direct-kernel snapshot path is live-proven again: the primary snapshot and all
ten refusal snapshots were created through `chvctl -> BFF -> CP -> agent ->
nwd` with terminal `SnapshotVm` tasks `Succeeded`, BFF `vm_snapshots` rows
`ready`, exact confined `config.json`/`memory-ranges`/`state.json` artifact
sets, unchanged persisted boot/config/sidecar/store bundle, and uninterrupted
same-guest execution. However, all eleven live `RestoreSnapshot` calls (the
primary restore plus all ten refusal cases) remained `RetryPending` with null
`error_code` and no typed `Failed` refusal. The same generation-accounting
mismatch in the agent Core `restore_snapshot` handler and dispatch-error
swallowing in the CP orchestrator remain present on this candidate: the
restore RPC is rejected before Core journaling and snapshot/boot validation,
and CP routes the swallowed error to non-terminal Core-execution observation.
Consequently the live restore refusal matrix did not produce typed Core
`BOOT_*` codes and successful restore/resume is **unproven**; the post-timeout
`chvctl vm start` was a cold respawn with a new CH PID and new guest boot ID,
not restore-resume. Cross-host migration remains **BLOCKED** on `#1246`
(production-default CH v53 seccomp TLS defect) and the absence of a second
node. No production code was changed. Issue `#1253` stays open and
direct-kernel remains **CODE-SUPPORTED, UNQUALIFIED**.

**Scope disclosure:** This was a docs/evidence-only lane on branch
`evidence/1253-snapshot-restore-requal-wave8` in worktree
`/tmp/opencode/chv-wave8-1253`, based on `origin/main`
`d9e2f1cf01d8741a9969621959cf1016a4216917`.
**Qualification candidate/baseline:** `d9e2f1cf01d8741a9969621959cf1016a4216917`
(`origin/main` merge PR `#1305` from `evidence/1253-snapshot-restore-requal`,
committed `2026-12-28T11:33:17+01:00`). It is a descendant of the Wave 7
candidate `79e5b8792cd28ed3602a788e1c6c133b895a9d67`; `git log
79e5b8792cd28ed3602a788e1c6c133b895a9d67..HEAD -- crates proto gen cmd ui
scripts/integration` produced no production-code changes. The staged release
binaries and all live run artifacts in this addendum were produced against
this candidate commit.
**Evidence commit:** this signed docs/evidence-only commit on the branch above,
with parent/qualification candidate `d9e2f1cf...`. It changed no production
code, migrations, proto/generated files, CLI/UI, capability token, or release
configuration, and committed no harness. The harness, build target, isolated
roots, and live qualification outputs were external under
`/tmp/opencode/qual-1253-wave8-*` and are preserved there; the failed
deployment was preserved for post-mortem at
`/tmp/opencode/qual-1253-wave8-root/deployments/chv-qual-failed-chv-qual-YgmCO5`.
The pre-existing host system CHV services, lab Cloud Hypervisor nodes, and host
network listeners were not stopped, restarted, or mutated by this lane; see
host isolation and guard evidence below.

**Bounded-timeout disclosure:** The external copied harness
`/tmp/opencode/qual-1253-wave8-harness/snapshot-migration.sh` differs from the
Wave 7 harness only in its `SCRIPT_HOME` path, its Wave 8 header label, and two
timeout constants: `RESTORE_TIMEOUT=180` (was `900`) and `RESUME_TIMEOUT=120`
(was `180`). No scenario assertion, expected outcome, product binary, or
product flag was changed. The shorter restore watch only bounded this run to
about 43 minutes; all eleven restore tasks were already non-terminal
`RetryPending` with the dispatch-error message immediately after acceptance,
and prior Wave 7 runs with the 900 s watch established that CP continues
polling indefinitely rather than reaching a terminal state.

## Environment, run provenance, and host safety

| Item | Value |
|------|-------|
| Qualification candidate/baseline commit | `d9e2f1cf01d8741a9969621959cf1016a4216917` (`origin/main` merge `#1305`); branch `evidence/1253-snapshot-restore-requal-wave8`; live binaries and run artifacts produced against this commit |
| Evidence commit | this signed docs/evidence-only commit on the branch above; no production, proto, migration, generated, UI/CLI, token, or release-status change |
| Build command | `CARGO_TARGET_DIR=/tmp/opencode/qual-1253-wave8-target cargo build --release --locked -p chv-controlplane -p chv-agent -p chv-stord -p chv-nwd -p chvctl` (rc `0`; `Finished release profile [optimized] target(s) in 1m 54s`; build log sha256 `8d2fa270634eca9c91e6023d6f78922066a0372840d43639e8e977c2c0d7b837`) |
| Release binaries staged in isolated qualification root | `chv-controlplane` `83659b3f21c06a09b31c0b738cd4d29d4c88a62388b0b6cfc70c64fbb38282e4`; `chv-agent` `b7f11e923f6ddfdc731e34ee5906030371a5dd5e25aaac7c3f396223bfc6be55`; `chv-stord` `e82070b55ea560be9d275eb7b9ac1e7790b4293e493501a793a737eb48a26f17`; `chv-nwd` `2142b69f5d21142009dd63357553dfe8da3f22f42324b918ee8c8ec83ce92ba1`; `chvctl` `01752dc924447ffb0b7ef0dc2b3adafb890e8217182a1cf0a3a00d0aa80b809d` |
| Host vs guest kernel | Host `6.8.0-155-generic`; nested guest / managed kernel `6.8.0-147-generic` (`x86_64`) |
| Hypervisor | `/usr/local/bin/cloud-hypervisor`, `cloud-hypervisor v53.0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`, real `/dev/kvm` present (`crw-rw---- root:kvm 10:232`) |
| VM / node | VM `53caac895b254d0975a871acf59f4356` (`qual-direct-1253`), node `qual-node-1`, platform UUID `e23f8e37-6e9f-48dd-9d0a-a51ee74d48fc`, boot-set digest `sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| Boot artifacts | Kernel object `41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f` (15,083,912 bytes); initramfs object `bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186` (30,707,872 bytes); firmware object `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`; cmdline `console=ttyS0 root=/dev/vda1 rw` |
| Initial guest boot | CH PID `2155`; guest boot_id `696975e2-f95b-4f53-b14f-1dca747de4f4`; direct-kernel banner `Linux version 6.8.0-147-generic`; marker and heartbeats present |
| Isolated execution | `unshare --mount --propagation private --net --pid --fork --mount-proc` namespace with fresh private netns loopback and bind-mounted isolated `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, and read-only images; fixed deploy loopback ports 8080/8443/8444/9100-9103 existed only in the private netns; real `chv-nwd` ran inside it |
| Wrapper / scenario interval (UTC) | Wrapper `2026-12-28T10:37:07Z` to `2026-12-28T11:20:04Z`; scenario export finished `2026-12-28T11:19:58Z`; deploy rc `1` |
| Scenario result | `scenario_rc=1`, `qual_errors=54`, `qual_warnings=0` in archived `result.txt`; live log contains 546 `[QUAL][PASS]` and 56 `[QUAL][FAIL]` lines (including wrapper non-zero and preserved-deployment teardown lines) |
| Live run log / metadata | `/tmp/opencode/qual-1253-wave8-live-run.log` sha256 `d0ff0daf2bfca883cb05b4d72bfd4089a1decd183f050f2aa309a652108986f5`; `/tmp/opencode/qual-1253-wave8-wrapper-meta.txt` sha256 `4400611b47c247d46d4931b67bc079f3a281a6b3ad0a0f727207801c66b50276` |
| Archived evidence | `/tmp/opencode/qual-1253-wave8-harness/artifacts/run-20261228T103728Z/` (DB snapshots, logs, console captures, snapshot/refusal/restore artifacts, harness copies) |
| Preserved failed deployment | `/tmp/opencode/qual-1253-wave8-root/deployments/chv-qual-failed-chv-qual-YgmCO5/` (agent `core.db`, CP `controlplane.db`, logs/certs/configs; teardown passed all residue checks except expected preservation of this directory) |

**Host safety.** The host had active systemd services `chv-controlplane`
(PID `3566934`), `chv-agent` (PID `3567059`), `chv-stord` (PID `3566943`),
`chv-nwd` (PID `3566941`), and pre-existing unrelated lab Cloud Hypervisor
nodes PIDs `1426518`, `1426521`, `1426525`. A host guard capture was taken
before the run (`/tmp/opencode/qual-1253-wave8-host-guard-before.txt`, sha256
`0c3612af6e05301fb44d2fdc0599987e71fa2056ea53b47f9dbe49f990de226d`,
`2026-12-28T10:34:56Z`) and after teardown
(`/tmp/opencode/qual-1253-wave8-host-guard-after.txt`, sha256
`d517e1cd76fb009c7e5c0c8b1bdf88969afcc869e8a8556621dff47cac07853d`,
`2026-12-28T11:20:12Z`). Comparing the captures excluding the `captured_utc`
line shows only three added host-namespace listener lines
(`127.0.0.1:36393`, `:36711`, `:46579`) owned by PID `467779`, an unrelated
concurrently running `cargo test -p chv-controlplane-service --lib` test
process in another worktree `/tmp/opencode/chv-wave8-1208` that started at
`2026-12-28T11:06:09Z`; this lane did not spawn, stop, or modify it and left it
untouched. All other 162 lines are identical: the four host CHV systemd
service PIDs, start times, executable hashes, and active state are unchanged;
the same three lab PIDs are alive with the same start times/cmdlines; the
host listeners on 8080/8443/8444/9100-9103 are unchanged; and the hashes/state
under `/run/chv/nwd` and `/var/lib/chv/nwd` are identical. No qualification
`cloud-hypervisor`, CP, agent, stord, or nwd process leaked to the host (all
qualification processes were scoped to the private namespace and torn down).
Host CHV services and lab nodes remain active/running after the run.

## Qualification command provenance

The archived wrapper script is `/tmp/opencode/qual-1253-wave8-run.sh` (sha256
`b05f1aca3b1dae5817e95315a6129e0cd0e6df3b32f45094a343ff86bd729033`) and the
in-namespace launcher is `/tmp/opencode/qual-1253-wave8-launch.sh` (sha256
`4ed9ee42a9b10a966bba46555fa951b9406414ff88516159dc3fd817c936bcde`). The
wrapper staged the five candidate release binaries into the isolated root,
recorded the wrapper metadata (matching `worktree_head=d9e2f1cf...`,
`branch=evidence/1253-snapshot-restore-requal-wave8`, binary hashes, and
`deploy_rc=1` in `/tmp/opencode/qual-1253-wave8-wrapper-meta.txt`), and ran
`unshare` with the launcher and `deploy.sh --exec` as follows:

```bash
WORKTREE=/tmp/opencode/chv-wave8-1253
HARNESS=/tmp/opencode/qual-1253-wave8-harness
ROOT=/tmp/opencode/qual-1253-wave8-root
LAUNCH=/tmp/opencode/qual-1253-wave8-launch.sh
TARGET=/tmp/opencode/qual-1253-wave8-target
LOG=/tmp/opencode/qual-1253-wave8-live-run.log
cd "$WORKTREE"

# Stage release binaries from the current worktree build.
for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
    install -m 0755 -o root -g root "$TARGET/release/${b}" "$ROOT/bin/${b}"
done
printf '%s\n' "$(git rev-parse HEAD)" > "$ROOT/bin/CANDIDATE_SHA"
chown root:root "$ROOT/bin/CANDIDATE_SHA"
chmod 0644 "$ROOT/bin/CANDIDATE_SHA"

{
  echo "wrapper_started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "worktree_head=$(git rev-parse HEAD)"
  echo "branch=$(git rev-parse --abbrev-ref HEAD)"
  for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
      sha256sum "$ROOT/bin/${b}"
  done
} > /tmp/opencode/qual-1253-wave8-wrapper-meta.txt

set +e
GUEST_IMAGE=noble-server-cloudimg-amd64.img \
QUAL_REPO="$WORKTREE" \
unshare --mount --propagation private --net --pid --fork --mount-proc \
  "$LAUNCH" bash -c "cd '$WORKTREE' && exec bash scripts/integration/qual/deploy.sh --binary-dir /var/lib/chv-qual/bin --exec '$HARNESS/snapshot-migration.sh'" \
  > "$LOG" 2>&1
rc=$?
set -e
{
  echo "wrapper_finished_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "deploy_rc=$rc"
} >> /tmp/opencode/qual-1253-wave8-wrapper-meta.txt
echo "deploy_rc=$rc log=$LOG"
exit "$rc"
```

Inside the private namespace, `/tmp/opencode/qual-1253-wave8-launch.sh`
performed the mount isolation and loopback setup before `exec`ing the
`bash -c` deploy command above:

```bash
#!/usr/bin/env bash
set -euo pipefail
# Runs inside a private mount+net+pid namespace created by the wrapper.
# Bind-mount isolated qualification roots so fixed deploy.sh paths and ports
# cannot touch the host CHV deployment.
mount --bind /var/lib/chv-qual/images /tmp/opencode/qual-1253-wave8-root/images
mount -o remount,bind,ro /tmp/opencode/qual-1253-wave8-root/images
mount --bind /tmp/opencode/qual-1253-wave8-run /run
mount --bind /tmp/opencode/qual-1253-wave8-varlibchv /var/lib/chv
mount --rbind /tmp/opencode/qual-1253-wave8-root /var/lib/chv-qual
ip link set lo up
exec "$@"
```

The resulting live log (`/tmp/opencode/qual-1253-wave8-live-run.log`, sha256
`d0ff0daf2bfca883cb05b4d72bfd4089a1decd183f050f2aa309a652108986f5`) begins
with the candidate SHA and runs `deploy.sh` plus
`/tmp/opencode/qual-1253-wave8-harness/snapshot-migration.sh` (harness copies
archived under `harness/` with the hashes in the evidence-hash table below).
No additional host setup or deployment commands were run by the wrapper.

## Live snapshot creation: PASS

The direct-kernel VM was created, imported/prepared, and booted live with real
`chv-nwd` networking and pinned CH v53.0 on real `/dev/kvm`. The primary
snapshot and all ten refusal snapshots were then created live while the VM was
Running. Every one of the eleven `SnapshotVm` operations reached terminal
`Succeeded` with empty error code; every BFF `vm_snapshots` row reached
terminal `ready` with `operation_id` equal to the accepted task ID,
`dispatch_correlation_id` equal to the confined snapshot path, and empty error
fields. Each snapshot directory contained exactly the three expected artifacts
(`config.json`, `state.json`, `memory-ranges`) under the confined path
`/var/lib/chv-qual/deployments/chv-qual-YgmCO5/agent/vms/53caac895b254d0975a871acf59f4356/snapshots/<snapshot_id>`.

| Snapshot name | Snapshot ID | `SnapshotVm` task ID |
|---------------|-------------|----------------------|
| `l3b-primary` | `9afacc51015c74f5001c5803ed3e681a` | `SnapshotVm-00153a98eb0e0de46fb56a8c4f3892f8` |
| `l3b-refusal-missing_snapshot_artifact` | `541153711203d75ff5d8cfac374470f4` | `SnapshotVm-53de7b7ba8826788d74155ff0f80b1c2` |
| `l3b-refusal-boot_snapshot_mismatch` | `99e0f95f9f7d6cfec11f60fa576baf33` | `SnapshotVm-0118288c6f2b958fa089d8db85b5b9c3` |
| `l3b-refusal-identity_missing` | `74ef533840a27a8d87483ee5c749a221` | `SnapshotVm-5e7e959b33072caaae43887e404432c1` |
| `l3b-refusal-identity_invalid` | `aa600f4306a7864ccdfd3a2f17a2f305` | `SnapshotVm-a650da7b9bba44e6914f16deb09abc97` |
| `l3b-refusal-identity_mismatch` | `6d280512cf970e61de11e2a184b9afdf` | `SnapshotVm-bc066c70316a7185d56361c44ac3ec04` |
| `l3b-refusal-payload_mismatch` | `3040e616f0f751f01b1b6936d5102660` | `SnapshotVm-3dacd9ef7ae7fe34222cecd791dd3c32` |
| `l3b-refusal-boot_set_missing` | `3e06f0bff9915c694f9a770d4a19f914` | `SnapshotVm-38040e6f7ebaa2ddef808d17fcbe3f60` |
| `l3b-refusal-manifest_digest_mismatch` | `1b0fc0facfcce24ef22d961a0538580e` | `SnapshotVm-b1a26c47b1db1e612ffd3116a84110a6` |
| `l3b-refusal-object_missing` | `48a6b7984d6cdba447892422137c52cb` | `SnapshotVm-b5123f806555ddadf5a6d1f99313aa0f` |
| `l3b-refusal-object_digest_mismatch` | `8203237e0c8729bdc9879f5c4e1dc1fc` | `SnapshotVm-ffdb5da7a4f28bc6f874ae9eda67d480` |

Primary snapshot exact artifacts (also unchanged across all refusal cases):

| Artifact | Size | SHA-256 |
|----------|------|---------|
| `config.json` | 2,447 bytes | `fc6d6d0e3d7118c673b1f3337cced1b24a2ddf64d65c36d32909895a62eb8ece` |
| `state.json` | 74,844 bytes | `b3cb363aa1826dd0cd1a2bd7183f3273b16380ecdebcbcd7a228ec122754fef1` |
| `memory-ranges` | 1,073,741,824 bytes | `9db9aecf505221132105ea02fda01973747ac5f6f267de3766f1c9a5f4bb56d3` |

Persisted boot/config/sidecar/store bytes matched the baseline before
snapshotting, after snapshot creation, after StopVm, and after all refusal
cases: `vm-config.json` sha256
`5f8cede509bc1e94a98d01495be9f0a84524332151c34d1bacc4fd3705a01af9`,
`vm-boot-identity.json` sha256
`01c68eafd573b1312bb8057e11d2d3ba3d221e2f381b4d3acd9332ab0530c715`,
boot-set manifest sha256
`7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`,
kernel object sha256
`41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`,
initramfs object sha256
`bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186`,
firmware object sha256
`dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`.
The verified persisted state remained `mode=direct_kernel`,
`boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`,
kernel release `6.8.0-147-generic`, cmdline
`console=ttyS0 root=/dev/vda1 rw`, platform UUID
`e23f8e37-6e9f-48dd-9d0a-a51ee74d48fc`, platform serial
`53caac895b254d0975a871acf59f4356`, with firmware digest empty. Snapshot
creation kept the same CH PID `2155`, exactly one scoped CH process, the same
guest boot_id `696975e2-f95b-4f53-b14f-1dca747de4f4`, and resumed guest
heartbeats (1 -> 33, same boot_id) after snapshotting. StopVm
(`StopVm-5fb508df4cf3b1a0cd52b356ea766cee`) then reached `Succeeded`; the VM
was explicitly observed `Stopped`, the scoped CH process was reaped, and no
restore marker or staging existed.

## Live restore refusal matrix: mutation hygiene PASS, typed Core refusals NOT PROVEN

All ten planned refusal cases were exercised live against the stopped VM with
a non-vacuous mutation applied, the restore dispatched, the refusal task
observed, the mutation restored with exact-byte verification, and persisted
bundle/snapshot artifacts rechecked. Every case retained `VM Stopped` (including
explicit observed state), produced no restore marker, left restore staging at
0, spawned no scoped CH process, left the persisted config/sidecar/store bundle
unchanged and equal to baseline, and restored all snapshot artifact
hashes/metadata exactly to creation state. Final post-refusal verification
confirmed direct-kernel boot mode/digest/kernel/cmdline unchanged with empty
firmware digest (no firmware fallback).

The two snapshot-local mutation targets were proven non-vacuous and
snapshot-local:

- `missing_snapshot_artifact` targeted snapshot
  `541153711203d75ff5d8cfac374470f4`'s own
  `.../snapshots/541153711203d75ff5d8cfac374470f4/memory-ranges` (existed,
  1,073,741,824 bytes, sha256
  `8c7eb6b91088d48da0823bd89fe42b20837c12c5f721537fcca9c2c02a3ad9f2`;
  removed, then restored byte-exact).
- `boot_snapshot_mismatch` targeted snapshot
  `99e0f95f9f7d6cfec11f60fa576baf33`'s own
  `.../snapshots/99e0f95f9f7d6cfec11f60fa576baf33/config.json` (existed,
  2,447 bytes, sha256
  `fc6d6d0e3d7118c673b1f3337cced1b24a2ddf64d65c36d32909895a62eb8ece`;
  mutated to sha256
  `1890a69118d2c5d1d1c40993090017f7b434ee3d4073396485caeb7f1bdb7255`,
  then restored byte-exact).

The other eight mutations targeted the persisted boot identity/boot-artifact
store (`identity_missing` removed `vm-boot-identity.json`; `identity_invalid`,
`identity_mismatch`, and `payload_mismatch` mutated that sidecar;
`boot_set_missing` removed the manifest; `manifest_digest_mismatch` mutated the
manifest; `object_missing` removed the kernel object; `object_digest_mismatch`
mutated the kernel object). All were confirmed non-vacuous (target existed and
was removed or bytes changed) via archived mutation manifests/logs, and were
restored byte-exact with bundle equality to baseline. Every case's restored
snapshot artifacts matched creation exactly, and the primary snapshot artifacts
remained unchanged across all refusals.

However, **none of the ten refusal restore tasks reached terminal `Failed` or
produced the expected typed Core `BOOT_*` code**:

| Case | Snapshot | Restore task ID | Expected typed code | Observed task status / error_code |
|------|----------|-----------------|---------------------|-----------------------------------|
| `missing_snapshot_artifact` | `541153711203d75ff5d8cfac374470f4` | `RestoreSnapshot-6a987285cbee114b2764b8f49f2de0fc` | `INVALID_REQUEST` | `RetryPending` / empty |
| `boot_snapshot_mismatch` | `99e0f95f9f7d6cfec11f60fa576baf33` | `RestoreSnapshot-3dc85cebc6fc9b958a2ad37d9153827b` | `BOOT_SNAPSHOT_MISMATCH` | `RetryPending` / empty |
| `identity_missing` | `74ef533840a27a8d87483ee5c749a221` | `RestoreSnapshot-b22610e78d4a55a48c1dfd9c75d50982` | `BOOT_IDENTITY_MISSING` | `RetryPending` / empty |
| `identity_invalid` | `aa600f4306a7864ccdfd3a2f17a2f305` | `RestoreSnapshot-b2ce9b4056507ba4b42fc941bb0ebca8` | `BOOT_IDENTITY_INVALID` | `RetryPending` / empty |
| `identity_mismatch` | `6d280512cf970e61de11e2a184b9afdf` | `RestoreSnapshot-59358255a2550ddcae6904b55a27d06f` | `BOOT_IDENTITY_MISMATCH` | `RetryPending` / empty |
| `payload_mismatch` | `3040e616f0f751f01b1b6936d5102660` | `RestoreSnapshot-67b9f5a18ed7dc89eea807fb6103c484` | `BOOT_PAYLOAD_MISMATCH` | `RetryPending` / empty |
| `boot_set_missing` | `3e06f0bff9915c694f9a770d4a19f914` | `RestoreSnapshot-4edea2a9f992e0e5f621daaad0b6c78f` | `BOOT_ARTIFACT_SET_MISSING` | `RetryPending` / empty |
| `manifest_digest_mismatch` | `1b0fc0facfcce24ef22d961a0538580e` | `RestoreSnapshot-cfc34b1725056935dbe586071be2f984` | `BOOT_ARTIFACT_DIGEST_MISMATCH` | `RetryPending` / empty |
| `object_missing` | `48a6b7984d6cdba447892422137c52cb` | `RestoreSnapshot-e749ed3ab1aefe0a33733fedae941611` | `BOOT_ARTIFACT_UNAVAILABLE` | `RetryPending` / empty |
| `object_digest_mismatch` | `8203237e0c8729bdc9879f5c4e1dc1fc` | `RestoreSnapshot-6eff4c72f63ac74b1a30f61e8868505c` | `BOOT_ARTIFACT_DIGEST_MISMATCH` | `RetryPending` / empty |

Each case's task-get/parsed evidence shows status `RetryPending`, null
`error_code`, null `finished_unix_ms`, and `error_message=core-managed
operation execution state is unknown after a dispatch error` at observation,
and each case failed the harness assertions for terminal `Failed` and typed
`error_code`. The restore tasks were accepted by CP and created as Core-managed
`RestoreSnapshot` operations, but the agent rejected the RPC before
journaling/Core validation and CP never surfaced that rejection as `Failed`.
The observed "no marker / no staging / no CH / bundle unchanged" checks in the
refusal cases are consistent with a dispatch that never executed a restore, so
they prove mutation restoration and absence of side effects around that
rejected dispatch; they **do not** prove the intended Core `BOOT_*` refusal
behavior.

## Successful restore/resume and heartbeat continuity: NOT PROVEN

The primary restore (`9afacc51015c74f5001c5803ed3e681a`, task
`RestoreSnapshot-8ff291d24c99aaceefdc4c42fae92fad`, started
`2026-12-28T11:10:04Z`) was accepted by BFF/CP and watched by `chvctl` for
180 s until timeout. It stayed `RetryPending` with null `error_code`,
`finished_unix_ms=null`, and error message
`core-managed operation execution state is unknown after a dispatch error`.
No `restore-marker.json` was ever written; no fresh restored-paused CH process
spawned (scoped CH PID count stayed 0); the VM remained explicitly observed
`Stopped` in BFF after the timeout
(`restore-success/vm-get-restored-paused.json` shows `power_state=Stopped`,
`explicit_observed_power_state=Stopped`, `runtime_status=Stopped`). The
harness's later `chvctl vm start` performed a cold `StartVm`
(`StartVm-58d98d6886ee3a073ee521e20df34e6f`, `Succeeded`
`2026-12-28T11:16:40Z`) spawning new CH PID `8645` and a new guest boot_id
`2582119c-248e-495f-962d-130d12cc1db6` (new console banner
`Linux version 6.8.0-147-generic`; the prior console preserved the old boot_id
`696975e2-f95b-4f53-b14f-1dca747de4f4`). The expected same restored CH process
and post-resume same-pre-snapshot-boot_id heartbeat both timed out/failed.
Several harness `PASS` labels in this section are vacuous absence checks
(marker absent, staging 0, empty restored VMM JSON/argv/PID file, fresh-console
counts 0) and the "restore-marker resume" label is inaccurate because no marker
ever existed; none is restore/resume evidence.

## Confirmed live product defect recurring on current main: `RestoreSnapshot` generation mismatch and dispatch-error swallowing

All eleven CP `RestoreSnapshot` operations stuck `RetryPending` with null
`error_code`: all eleven have `expected_generation = 1798454372505` (the
StopVm desired generation), while their own `desired_generation` values are
later timestamp values (`1798454385685` through `1798456204945`). Their
`dispatch_attempts` values were 154-793 (sum 5,129) at evidence export. The
first CP log lines after each restore acceptance show no terminal outcome; the
first four CP operations later carry the degraded polling message `the node
has not reported a terminal outcome for this operation within the expected
window; continuing to poll at a reduced cadence`, while the remaining seven
retain `core-managed operation execution state is unknown after a dispatch
error`. Agent `core.db` contains zero restore operations and zero restore
events: its operations are only `create_vm` 1, `snapshot_vm` 11, `stop_vm` 1,
and `start_vm` 2, and its last events before the cold start are StopVm success
at sequence 42, then cold StartVm at sequences 43-45. The agent log has zero
restore-handler mentions; the CP log shows restore dispatch audit lines and
degraded polling warnings but no underlying `InvalidArgument` line because the
orchestrator swallows it.

The candidate code on `d9e2f1cf` contains the same defect path as Wave 7:

1. CP desired-state generations are millisecond timestamp values allocated by
   `crates/chv-controlplane-store/src/generation.rs` `allocate_generation`
   (`MAX(..., now_ms)`). In this run's CP DB, `CreateVm` is generation `1`,
   initial `StartVm` is `1798454283517`, StopVm
   (`StopVm-5fb508df4cf3b1a0cd52b356ea766cee`) has desired generation
   `1798454372505`, and the eleven `SnapshotVm` operations use timestamp
   generations. CP restore admission
   `crates/chv-controlplane-service/src/lifecycle.rs` `restore_snapshot` (line
   13378) calls `prepare_core_restore_snapshot` (line 4511), which validates the
   caller's `request.expected_generation` against the current CP
   `vm_desired_state.desired_generation` and records the accepted operations'
   `expected_generation` as `1798454372505`.
2. At dispatch, `crates/chv-controlplane-service/src/orchestrator.rs` lines
   6924-6947 reads `row.expected_generation` and passes it as the proto
   `RestoreSnapshotRequest.expected_generation`.
3. The agent Core handler `crates/chv-agent-core/src/agent_server.rs`
   `restore_snapshot` (line 9396) resolves `legacy_expected_core_version`
   (line 9451) before journaling; on first arrival it reads the Core VM's
   `resource_version` via the authority lookup. Core DB `vms.resource_version`
   ended at `4`: `StopVm` request carried `expected_vm_version=2` (advancing
   to 3 after the stop), the cold `StartVm` carried `expected_vm_version=3`
   (advancing to 4), and no restore operation was ever journaled. Thus during
   all restore dispatches the resolved Core version was 3, and the handler's
   binding at lines 9463-9472 compares `1798454372505` against `3`, returning
   `Status::invalid_argument` with the message `expected_generation ...
   does not match the resolved expected Core VM version ...` before the
   journal/adapt/runtime restore validation at line 9473. This is the same CP
   desired-generation vs Core resource-version namespace mismatch, not a
   snapshot payload problem.
4. In `crates/chv-controlplane-service/src/orchestrator.rs`, the dispatch ack
   error path lines 9902-9939 classifies Core-managed rows via
   `is_core_managed_restore_snapshot_row` (line 802) and, for any error other
   than `Unimplemented`/`StaleGenerationRefused`, replaces it with the generic
   `core-managed operation execution state is unknown after a dispatch error`
   message and routes it to `poll_core_operation_execution` without logging the
   underlying `InvalidArgument`. Because the agent never journaled an operation
   to poll, CP loops `RetryPending` indefinitely (degrading to reduced cadence)
   and `chvctl` watches timeout. The exact returned error string is proven by
   the candidate code path plus the live absence of a Core journal row and the
   generic error message; it was not emitted to the archived agent log because
   the CP swallowed it.

This defect simultaneously blocks the live `BOOT_*` refusal matrix (the handler
rejects before snapshot/boot validation) and successful restore/resume. Per the
lane rule, no production code was modified to change expectations. The
qualification result is a live failure at restore dispatch, not a snapshot
failure: snapshot creation is re-proven PASS on current main, while restore
remains unqualified.

## Cross-host migration: BLOCKED (not attempted)

Cross-host migration was not attempted and remains **BLOCKED / UNQUALIFIED**.
The deployment has only one node (`qual-node-1`), with no second node or
multi-node artifact distribution. In addition, the production-default CH v53.0
seccomp TLS migration defect tracked by `#1246` remains unfixed; ADR-056
requires native mTLS for every `tcp:` memory stream and forbids plaintext
fallback. This run did not use plaintext fallback, `--seccomp false`, `log`, or
`errno`, and did not re-prove `#1246` locally. Cross-host migration stays
unqualified on both the `#1246` blocker and the missing second node/distribution.

## L1 requirement matrix

| L1 requirement | Result |
|----------------|--------|
| Live snapshot create task terminal `Succeeded`, row terminal `ready`, exact `config.json`/`memory-ranges`/`state.json` under confined path | **PASS** — all 11 live snapshots (primary + 10 refusal snapshots) satisfied this on current main. |
| Persisted boot identity/config/sidecar/boot set manifest/kernel/initramfs/firmware/cmdline/platform identity preserved | **PASS** — baseline hashes and verified fields unchanged through snapshot creation, stop, and all refusal cases. |
| Live restore refusal matrix reaches Core validation and yields typed `BOOT_*` codes | **FAIL / NOT PROVEN** — all 10 restore tasks stayed `RetryPending`, error_code empty; rejected in pre-journal generation binding, never reached snapshot/boot validation. |
| Snapshot-local mutations non-vacuous | **PASS** — both snapshot-local cases (`missing_snapshot_artifact` memory-ranges removal, `boot_snapshot_mismatch` config mutation) targeted and changed the intended snapshot's artifact and restored byte-exact; all other mutation manifests also non-vacuous and restored byte-exact. |
| No restore marker/staging/spawn and bundle unchanged after refusals | **Observed but not proof of Core refusal** — checks passed, but dispatch never journaled/executed a restore; no typed refusal occurred. |
| Successful restore/resume: restored-paused CH spawn, durable marker, same guest boot identity/heartbeat continuity, marker cleared | **FAIL / NOT PROVEN** — primary restore timed out `RetryPending`; no marker/spawn; later `chvctl vm start` was a cold respawn (new CH PID `8645`, new boot_id `2582119c-248e-495f-962d-130d12cc1db6`); same-boot-id heartbeat failed; marker-absent checks vacuous. |
| Cross-host migration leg | **BLOCKED** — `#1246` production-default seccomp TLS defect and no second node/distribution; not attempted, no plaintext/seccomp bypass. |
| `#1253` status / qualification claim | **Remains open; NOT QUALIFIED.** Direct-kernel remains **CODE-SUPPORTED, UNQUALIFIED**; no full qualification claim is made. |

## Archived evidence hashes

All paths below are relative to
`/tmp/opencode/qual-1253-wave8-harness/artifacts/run-20261228T103728Z/`
unless absolute. SHA-256 values:

| Evidence file | SHA-256 |
|---------------|---------|
| `result.txt` | `8318e0e1b30eafd5f7cab329ba84b9bedd5a15c3fdf3551f8bb3895441cf5421` |
| `logs/agent.log` | `578893ea7c64e4f64bae03626edc579a151822ba8e86d0673241f28fc2d5295f` |
| `logs/controlplane.log` | `2f9b31c255ad290756fbd2c147d43b6aa7b82a9e1fc7afb7c0a02797ed99c521` |
| `logs/nwd.log` | `44510cf2d18f60ef1800478a119eb08366d888cf067c2a6b6be4843504d41f32` |
| `logs/stord.log` | `a34b131a518902f05e8b4b413630bae77f767bb29b863b2d8a0b6dc79c96d20b` |
| `db/operations.txt` | `396a78390a567bf8ed29492a13b7c3e625ff39db5d013f60b2c5fac87182fc5f` |
| `db/vm-snapshots-rows.txt` | `7994fb43d973913b884d391f00dbcccb897c3a6315868058c580877ecaf07744` |
| `db/controlplane.db` | `a2786e12d1b6960cf2d0301fbe90c4a574289c22f66bdc5ba01dac3c4b91ffdd` |
| `db/core.db` | `217ce30e81fc666472f7e8f6ab404b4927842ecc355029accbccd366c3ba8325` |
| `direct/persisted-bundle-baseline.txt` | `9c664748b8dc1d386902228ee824b9eb0069612a0a24a50302dfa471651f19da` |
| `direct/snapshot-list.json` | `0177960e98178c1c8408050f97935f2b6604ca17b3a4bc28ea647013509783da` |
| `direct/vm-get-initial.json` | `9cdcb8df75ac44324017945e645dd9ae631b8924e8903ff5c543e060e7833c59` |
| `direct/boot-set-manifest.json` | `7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| `snapshot-ops/primary/artifacts-after-ready.txt` | `2715bd6090ef52d26328bf2cf4c823fbdd45f0a207d6041447ba8cd5ec78e570` |
| `states/direct-initial.verify.txt` | `82937f9ef8a93374d5709be2f49a56d413a76de0f9bac864a4730b74dbff88f9` |
| `states/after-snapshots.verify.txt` | `d7942d30f8f1bfdfd0141421d4119788c316aee5806936c6374c8de79d79ad73` |
| `states/stopped-before-refusals.verify.txt` | `d7942d30f8f1bfdfd0141421d4119788c316aee5806936c6374c8de79d79ad73` |
| `states/after-all-refusals-stopped.verify.txt` | `d7942d30f8f1bfdfd0141421d4119788c316aee5806936c6374c8de79d79ad73` |
| `states/restored-paused.verify.txt` | `d7942d30f8f1bfdfd0141421d4119788c316aee5806936c6374c8de79d79ad73` |
| `stop/vm-get-stopped-observed.json` | `56ef87a123e1580167f5c088d06f2fc25c590d28362a9bb75942b969f4b2197b` |
| `console/direct-initial.console.log` | `a623b835d914e1dd661ae2b54b83f1cef96b87acb149a0d626108125a4211466` |
| `console/after-snapshots.console.log` | `ebf61457948a30575fb97bc1d00935b08d33d159758c715e1200c5d2ccda5913` |
| `console/restored-failed-heartbeat.console.log` | `2fbeb3b754dfeea39f4af93fd2b912a82f8a8610b8ead9d42e15fc39105ad24b` |
| `restore-success/primary-artifacts-before-restore.txt` | `2715bd6090ef52d26328bf2cf4c823fbdd45f0a207d6041447ba8cd5ec78e570` |
| `restore-success/task-get.json` | `28f7b18f4544839202898c0440918af566a0f3840e4953aed5c47657cb6124cf` |
| `restore-success/restore-cli.json` | `aac7c3287db0ee5622067760af9a8d18d51af9dc10d3eba7a210720893dc69c9` |
| `restore-success/restore-cli.stderr` | `86cf454d9b07910a2edef3fd4a67d487cfbf0040db2215134b49765427d188d9` |
| `restore-success/vm-get-restored-paused.json` | `abcb76491dceff6209b2c97d8b578b89911866113b1e2b104bc310a9f257f0da` |
| `restore-refusals/missing_snapshot_artifact/mutation-manifest.json` | `a9a6da88739b4f640852ffc6aa38c025058b1086d338e597b6fdacd5969e19fb` |
| `restore-refusals/boot_snapshot_mismatch/mutation-manifest.json` | `26321e2c6a317a1aa7525db4d8c1598e0b9e807ef863b9dfe99dab1069e84f29` |
| `harness/snapshot-migration.sh` | `76bc5f9f0e20c4f0b06caace0431b0c26c6b58d03106babc8c2a8c827d9cc4cf` |
| `harness/mutate_case.py` | `d7a63b1a1bdd0c9ee3e69834422e7edf0eb460e9e72234ab3fd488e313d76ef6` |
| `harness/verify_state.py` | `d9a64a6802b05c3657496cdeb6b5de1a99d49bacbab1a174b60af9b7c992df54` |
| `harness/marker-user-data.yaml` | `183257354d5d0b7389d93ee3e7a6eb66d70c1ee301a9b835e339153097095c95` |
| `/tmp/opencode/qual-1253-wave8-live-run.log` | `d0ff0daf2bfca883cb05b4d72bfd4089a1decd183f050f2aa309a652108986f5` |
| `/tmp/opencode/qual-1253-wave8-wrapper-meta.txt` | `4400611b47c247d46d4931b67bc079f3a281a6b3ad0a0f727207801c66b50276` |
| `/tmp/opencode/qual-1253-wave8-host-guard-before.txt` | `0c3612af6e05301fb44d2fdc0599987e71fa2056ea53b47f9dbe49f990de226d` |
| `/tmp/opencode/qual-1253-wave8-host-guard-after.txt` | `d517e1cd76fb009c7e5c0c8b1bdf88969afcc869e8a8556621dff47cac07853d` |
| `/tmp/opencode/qual-1253-wave8/host-guard.sh` | `b3dcbb68794afb3e479035f0c10d806c58396944a37c834a85cd459115f9d2a0` |
| `/tmp/opencode/qual-1253-wave8-launch.sh` | `4ed9ee42a9b10a966bba46555fa951b9406414ff88516159dc3fd817c936bcde` |
| `/tmp/opencode/qual-1253-wave8-run.sh` | `b05f1aca3b1dae5817e95315a6129e0cd0e6df3b32f45094a343ff86bd729033` |
| `/tmp/opencode/qual-1253-wave8-build.log` | `8d2fa270634eca9c91e6023d6f78922066a0372840d43639e8e977c2c0d7b837` |

## Non-claims and handoff

- This addendum **does not** qualify full direct-kernel snapshot/restore. It
  live-proves snapshot creation (task/row/artifacts/bundle preservation) and
  non-vacuous refusal mutation application/restoration on current main, and
  independently confirms that the live `RestoreSnapshot`
  generation-accounting plus dispatch-error-swallowing defect remains.
- Typed Core `BOOT_*` restore refusal codes, no-fallback refusal behavior
  through Core validation, durable restore markers, restored-paused CH spawn,
  same-boot-id resume/heartbeat continuity, and marker clearing remain
  **unproven live** in this Wave 8 run (existing automated tests remain test
  coverage only; the Wave 6 and Wave 7 addenda above are historical).
- Cross-host migration remains unqualified/blocked (`#1246`, no second node);
  no plaintext TCP fallback, `--seccomp false`, `log`, or `errno` was used.
- No production code, migration, proto/API, CLI/UI, capability token, or
  release configuration was changed in this evidence lane. The confirmed
  defect is recorded for a separate follow-up fix and full-stack re-run before
  any qualification claim. Issue `#1253` stays open and direct-kernel remains
  **CODE-SUPPORTED, UNQUALIFIED**; firmware remains the default boot mode.
- High-risk disclosure: snapshot/restore and cross-host migration are
  high-risk paths (data-loss, lifecycle authority, isolation). The isolated
  namespace and before/after host guard show the host CHV stack and unrelated
  lab nodes were not stopped, mutated, or restarted; the only guard difference
  is the unrelated concurrent cargo-test listener documented above.
