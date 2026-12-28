# Issue #1213: ISO media attachment and boot-order L7 nested-KVM requalification (Wave 8, failed on live defect)

**Date:** 2026-12-28
**Issue:** #1213 (ISO/CD-ROM media attachment and firmware boot-order ordering)
**Candidate:** `e1fb50c0985a82ae48b0b571c96cd2cfd885d3d2` (tree
`f253681131ff42f232771e641449e2811f58ac50`, parent
`8dd9a069a64cac2486101bd6ac23a8ef69a278e4`, branch
`feat/1213-iso-media-boot-order`)

## Status and outcome

**FAILED live qualification. #1213 is not qualified by this run.** The
production-default refusal matrix passed, and most of the capability-injected
ISO media, boot-order, storage-coordination, and start/respawn hardening legs
passed. The ISO media scenario failed on a genuine candidate defect observed
live: after ordinary storage attach/detach on a direct-kernel VM, a subsequent
`AttachIsoMedia` was accepted by the BFF/CP but rejected by the agent Core with
`STALE_GENERATION`, because ordinary storage operations journaled newer
`legacy_generation` values under the same `vm_id` than the generation the CP
passed for the media operation.

Per the run rules, the qualification was stopped on that live defect. Candidate
source/worktree was not patched and no host workaround was applied. No
capability token was enabled or advertised by default; the two qualification
tokens were injected only through an isolated DB-only harness injector and were
cleanly reverted before final probes.

Exactly three qualification attempts were executed, and all three failed:

1. Attempt 1 failed on a harness guest-probe self-match (marker/UDF strings in
   the probe script matched themselves). The production-default gate passed.
2. Attempt 2 failed on three harness expectation bugs (default-off audit-row
   delta, non-owner volume-create/authz assumption, and CH v53 terminal state
   `Created` after guest ACPI shutdown under `--no-shutdown`). The
   production-default gate passed.
3. Attempt 3 exposed the live `STALE_GENERATION` defect plus two remaining
   harness bugs (dead-tamper console/marker empty-string normalization and
   direct-VM sidecar baseline expectation). The production-default gate passed
   again.

The earlier 371 PASS / 0 FAIL / 1 warning run on this issue predates the §12
deep-review hardening and ordinary-storage/create-baseline fixes. It is
historical evidence only and is not used as qualification evidence here.

## Candidate build and environment

- Candidate worktree `/tmp/opencode/chv-wave8-1213` remained clean and
  read-only at `e1fb50c0` during the run.
- Binaries were built from the exact candidate tree in detached worktree
  `/tmp/opencode/chv-wave8-1213-build` (HEAD `e1fb50c0`; only build-worktree
  `Cargo.lock` modified by the non-`--locked` release build) with target dir
  `/tmp/opencode/qual-1213-wave8c-target`. Build log
  `/tmp/opencode/qual-1213-wave8c-build.log` sha256
  `7901d66db62341ff1a4058c97da66e5aa22e1960b356d6226ac0acbc91246aaa`,
  `rc=0`, `Finished release profile [optimized] target(s) in 2m 38s`.
- Host: `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2
  12:32:28 UTC 2026 x86_64`, Ubuntu 24.04.5 LTS, `/dev/kvm` mode `660`
  `root:kvm`.
- Hypervisor: `/usr/local/bin/cloud-hypervisor`, Cloud Hypervisor `v53.0`,
  Migration Protocol Versions `0`, sha256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.

Staged artifact hashes (all under `/tmp/opencode/qual-1213-wave8c-root/`):

| Artifact | sha256 |
|---|---|
| `bin/chv-agent` | `62ff4e44d23761c84e48fe92f2a17912494bbe0b59c6fb5d30353e79ab11dacc` |
| `bin/chv-nwd` | `69c2c678484dab8a6511888168abdd46ea535dfccbe158a93e8226b975b02c78` |
| `bin/chv-stord` | `1f8222e8f2ee94777ff3f883ffd676a1734eeececb85f44c46d892bbce7a6178` |
| `bin/chv-controlplane` | `6c6aefca4ff31a2420c5d4371931f9336f8c4500454aef2fa002d3df221c8d64` |
| `bin/chvctl` | `84eb805c770d732df01905a39defbd63566ad239717e291a7ce138263b85a0c8` |
| `bin/CANDIDATE_SHA` | `09d9ce3fa9bf557572a5c739df84b0b55f974dd60c6b9bfb49b9e8cc955b64a7` |
| `hypervisor-fw` | `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| `images/noble-server-cloudimg-amd64.img` | `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9` |
| `images/ubuntu-noble-direct.raw` | `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584` |

Provenance file `/tmp/opencode/qual-1213-wave8c-provenance.txt` sha256
`ad8dac2f6e73124b179dc4f60727473b9bed8f8b01fb4fb0c327e71046032f2a`.

## Qualification-only harness adaptations (disclosed)

All harness files live outside the repository under
`/tmp/opencode/qual-1213-wave8c*`. The candidate source was not modified.

- `deploy.sh` differs from candidate
  `scripts/integration/qual/deploy.sh` only by adding
  `media_roots = ["/var/lib/chv-qual/media-1213"]` to the agent config.
- `launch.sh` wraps the isolated `unshare --mount --propagation private --net
  --pid --fork --mount-proc` launch with `mount --make-rprivate /`,
  bind-mounts isolated `/run`, `/var/lib/chv`, and `/var/lib/chv-qual`, and
  runs `ip link set lo up`.
- The capability injector is DB-only SQLite against the isolated CP DB, limited
  to adding/stripping exactly `iso-media-attach` and `boot-order-ordering`. It
  exits via `os._exit` on SIGTERM/SIGINT and never checkpoints or removes WAL
  sidecars. The control flag `/tmp/opencode/qual-1213-wave8c-cap-enabled` was
  removed and the injector stopped before final post-revert probes.
- Fresh real ISO fixtures were generated with `genisoimage`; the guest probe
  emits `CHV-ISO-QUAL`, `CHV-ISO-DEV`, `CHV-ISO-ROOT`, `CHV-ISO-PRESENT`,
  `CHV-ISO-ABSENT`, and `CHV-ISO-SCAN-DONE`, including `sig=CD001`,
  `udf=NSR02|NSR03|none`, `root_len`, `root_idlen`, and `root_id`.

Harness script hashes:

| Script | sha256 |
|---|---|
| `deploy.sh` | `05c6e8355f542a7c010f94ebe890b72daab73a363a4bc98d0018d6aea615bb9f` |
| `launch.sh` | `3b77f24a4067dbeb69125490bf912da997d89feeed16fc52b7733bedd76e5b66` |
| `lib.sh` (identical to candidate) | `941a2729a09a835d031a814b0cb91ce7c138ec949b0ef9f069befec44ecb68d7` |
| `helpers.py` | `9f0e1be075e017d5068e220103a8b378dfb235ccfa501e86ea32e654d6ff873b` |
| `cap_injector.py` | `c4050a473410731bece1385d199d919b69cadd6f41353562891bfffb9e0fe091` |
| `user-data.yaml` | `9d2a0b9cf4541dafcd352d04b5365171e6c2bb7b8bc57be79606075b332c9982` |
| `prod-gate.sh` | `a302bccef3a8cf5e64ea01e4265c9178478ebc04a02807a66124d1cc40626e70` |
| `iso-media.sh` (attempt 3) | `ce285bb3df2f285508d64992113135e3338ea95d8cd0be19260ae71d95925613` |
| `run-all.sh` | `fd52d4361354794f40a417d936285c2335918040d758b43968fca358bcdbb3a1` |

Candidate `scripts/integration/qual/deploy.sh` sha256 is
`a728a9ae7a8207370bac048d1ac5430c6351ab73f8f4373146bcb3417b61390a`;
`lib.sh` was byte-identical to the candidate copy.

## Executed command and archive layout

Outer invocation used private mount/net/pid namespace:

```text
GUEST_IMAGE=noble-server-cloudimg-amd64.img \
QUAL_REPO=/tmp/opencode/chv-wave8-1213 \
unshare --mount --propagation private --net --pid --fork --mount-proc \
  /tmp/opencode/qual-1213-wave8c/launch.sh \
  bash -c 'cd /tmp/opencode/chv-wave8-1213 && \
    REPO_ROOT_OVERRIDE=/tmp/opencode/chv-wave8-1213 \
    QUAL_REPO=/tmp/opencode/chv-wave8-1213 \
    bash /tmp/opencode/qual-1213-wave8c/deploy.sh \
      --binary-dir /var/lib/chv-qual/bin \
      --exec /tmp/opencode/qual-1213-wave8c/run-all.sh'
```

`run-all.sh` ran `prod-gate.sh` first, then `iso-media.sh`, under one isolated
deployment. Attempt 3 combined result
`/tmp/opencode/qual-1213-wave8c-run-all-result.txt` sha256
`7522b5540af901f4c4a7a1dbc6e86078896d9eb0baa399849a4a7a5fe81da1d9`:

```text
start_utc=2026-12-28T19:48:32Z
end_utc=2026-12-28T20:04:02Z
prod_gate_rc=0
iso_media_rc=1
```

Archives (all outside the repository):

- Attempt 1 evidence: `/tmp/opencode/qual-1213-wave8c-evidence/run-20261228T192817Z/`
  (2.7 MiB), `result.txt` sha256
  `a6b77c0aa69e8943878463bd35c5e2b756bdb72c6c6728f609005238153a4eae`
  (`scenario_rc=1`, `qual_errors=2`, `qual_warnings=0`, finished
  `2026-12-28T19:32:28Z`); live log
  `/tmp/opencode/qual-1213-wave8c-live-run1-harness-fail.log` sha256
  `c4a1fbfb6e89e549e32cf4e98ed154a000cd893d3018e24961e943b8c69cb33a`,
  preserved failed deployment under
  `/tmp/opencode/qual-1213-wave8c-failed-run1/`.
- Attempt 2 evidence: `/tmp/opencode/qual-1213-wave8c-evidence/run-20261228T193342Z/`
  (7.0 MiB), `result.txt` sha256
  `58df351fba0880762c6b2ca2e110bf886fb3c39947e4b718679c0645c172525d`
  (`scenario_rc=1`, `qual_errors=6`, `qual_warnings=1`, finished
  `2026-12-28T19:44:09Z`); live log
  `/tmp/opencode/qual-1213-wave8c-failed-run2/live.log` sha256
  `7dcfd8b6a704430b3788ff0b4f259db7fef9cae70cc0b68636d35ec15987d4ee`;
  run-all result sha256
  `6645bcd718ebed95fd300252c799939755ec54c49344efb7857f305df2e8f44d`;
  preserved deployment under
  `/tmp/opencode/qual-1213-wave8c-failed-run2/deployment/`.
- Attempt 3 evidence: `/tmp/opencode/qual-1213-wave8c-evidence/run-20261228T194838Z/`
  (1221 files, 11 MiB), `result.txt` sha256
  `dbf7404b6bd01d942205c70485979b5c35ca3c0376d04a7e1a983d01be0446e9`
  (`scenario_rc=1`, `qual_errors=14`, `qual_warnings=1`, finished
  `2026-12-28T20:04:02Z`); full live log
  `/tmp/opencode/qual-1213-wave8c-failed-run3/qual-1213-wave8c-live.log`
  sha256 `5ee19f96dec1ee6e0747d4bbc8d52bb4bfff921bfc6539cdbafa87a573c18fa4`
  (same copy at `/tmp/opencode/qual-1213-wave8c-live.log`); preserved failed
  deployment copy under `/tmp/opencode/qual-1213-wave8c-failed-run3/`.
- Attempt 3 production-default artifacts:
  `/tmp/opencode/qual-1213-wave8c-prod-artifacts/prod-20261228T194832Z/`
  (102 files, 2.2 MiB), `scenario_rc.txt` `0`, `probe-summary.json` sha256
  `fe6ca36defb6a32629eefc2bf19452ed1014cfcbb4f4efd4d1cce54e1951ba33`.
- Fixture manifest `/tmp/opencode/qual-1213-wave8c-fixture-hashes.txt` sha256
  `286247a79cea20eec9c99257b244b81ff5ed4fa01cc85608ad1612d93bc72431`;
  plain fixture `install.iso` sha256
  `77aedfcb8dc8a0b47b1ac5601bbdcec371fa2db5ba4c284686a37ef1f316c17d`,
  hybrid `install-udf.iso` sha256
  `1bd56ca962e1038848e4f4b1a9f5aa4700f56efdbb52bf68878b8ce57ed3b2c9`.
  Both host fixtures were unchanged after every run.

## Attempt failures and harness fixes

### Attempt 1 (2026-12-28T19:28:17Z archive; finished 19:32:28Z)

- Production-default gate `rc=0`.
- Failed because the guest probe itself contained the literal marker/UDF
  strings it searched for, so the baseline scan saw `found=1` instead of `0`
  (`CHV-ISO-SCAN-DONE boot_id=c1ac893f-5f3d-4a8c-91f3-035c424b1288 found=1`).
- Harness fix before attempt 2: construct the marker needle at runtime and
  avoid self-matching UDF strings in the probe.

### Attempt 2 (2026-12-28T19:33:42Z archive; finished 19:44:09Z)

- Production-default gate `rc=0`; scenario had 723 PASS / 8 raw FAIL, reported
  `qual_errors=6`, `qual_warnings=1`.
- Failures:
  1. Default-off audit delta assertion checked zero rows; the expected result
     was 31 new failed `volume.mutate`/`volume.mutate`-style refusal audit rows
     with no success row. Harness fixed to expect the exact 31 failed/denied
     rows and exactly one caller-header `operation_id=op-b-1213` row, and no
     success rows.
  2. Non-owner volume create/authz assertion assumed operator create was
     refused; candidate permits any operator to create their own volume and
     stamps `owner_id = claims.sub`, while owner/admin mutation requires ownership
     or admin. Harness fixed to assert operator self-create/ownership stamping
     and bidirectional non-owner mutate 403.
  3. Clean guest ACPI shutdown under CH `--no-shutdown` reports CH `vm.info`
     state `Created` with the VMM alive, not `Shutdown`. Harness fixed to
     accept `Created|Shutdown` and record the observed terminal state.
- `unreadable.iso` (mode 000) attach succeeded because agent/runtime runs as
  root; recorded as a root-DAC limitation warning, not a media-validation bug.

### Attempt 3 (2026-12-28T19:48:32Z–20:04:02Z)

- Production-default gate `rc=0`; full live log 1122 PASS / 17 raw FAIL / 1
  WARN. Scenario `result.txt` reports `qual_errors=14`, `qual_warnings=1`.
- Reconciliation of the raw 17 FAIL lines:
  - 15 scenario FAIL lines: 14 counted by the scenario (`qual_error` in the
    parent shell) plus one
    `wait_task_terminal called with empty task id` emitted inside a command
    substitution so its counter increment did not propagate to the parent.
  - 2 outer `deploy.sh` wrapper FAIL lines: `scenario exited non-zero (1)` and
    `teardown: test dir preserved for post-mortem`.
- Breakdown of the 15 scenario FAIL lines:
  - 2 are harness normalization bugs in the dead-VMM `swapped-paths` tamper
    probe (console bytes hash `e3b0c442...` was compared against empty string
    `''`; marker count `0` compared against `''`). Product behavior fail-closed
    as `ISO_MEDIA_INVALID` and left no CH residue; these are not product
    failures.
  - 3 are harness sidecar-baseline expectation bugs on the direct-kernel VM
    (`direct VM has no media sidecar before ordinary storage attach` and
    ordinary attach/detach sidecar absence). The preceding live empty
    `UpdateBootOrder-aa6fe2e95cf3151cf8a706736dc6d55a` legitimately persisted a
    sidecar with empty `media`/`boot_order` and
    `base_disk_order=["3ddcc3e2dd9fc1d1556cae5254762773"]`; candidate behavior
    was sidecar creation/coordination, not a product defect. The harness
    expectation was wrong and was not changed after the live defect.
  - 7 are direct-kernel ISO attach expectations that failed due to the genuine
    `STALE_GENERATION` live defect (attach terminal `Stale`, missing CP desired
    row, empty sidecar media, unchanged baseline disk order, missing ISO disk
    validation).
  - 4 are the direct-kernel detach cascade after the failed attach:
    detach HTTP 400 `BAD_REQUEST` `ISO media attachment 'iso-direct-1213' is not
    attached to vm ...`, empty task id, empty-task failure, and empty detach
    terminal status.
  - 1 is the scenario non-zero exit line propagated from the harness.
- Note: attempt 3's archived `direct-kernel/iso/direct-kernel-observed.txt` and
  `gaps.txt` contain stale placeholder text that hardcodes direct-kernel attach
  success. They must not be used as the observation of record; the raw JSON/DB/
  state artifacts and this document are authoritative.

## Production-default gate result (PASS)

Attempt 3 `prod-20261228T194832Z` ran 13 probes before capability injection:

| Probe | Result |
|---|---|
| `online-resize-valid`, `online-resize-nonexistent-volume`, `online-attach-valid`, `online-attach-nonexistent-volume` | HTTP 501 `FEATURE_UNAVAILABLE` before journaling (`online-volume-resize` / `online-volume-attach` disabled and unadvertised) |
| `malformed-type-online`, `missing-generation-core-resize`, `online-attach-derived-attachment`, `online-attach-missing-vm`, `online-field-on-detach`, `online-resize-attachment-without-online`, `online-resize-missing-attachment`, `online-resize-unsafe-attachment` | HTTP 400 `BAD_REQUEST` with typed validation messages |
| `stale-generation-offline-resize` | HTTP 409 `CONFLICT`; `expected_generation 999 does not match volume 9a776dd9efd96c02b5b71afc6f845a24 current generation 1` |

State diffs: audit log grew `5 -> 18`, exactly 13 new failed `volume.mutate`
rows (8×400, 1×409, 4×501); zero diffs in operations, capabilities, volume
desired/observed state, backing file sha/stat, stord sessions, and audit outbox.
`volume.create` returned HTTP 200; volume id
`9a776dd9efd96c02b5b71afc6f845a24`, backing path
`/var/lib/chv-qual/deployments/chv-qual-vtIhpz/stord/9a776dd9efd96c02b5b71afc6f845a24.img`
sha256 `3b6a07d0d404fab4e23b6d34bc6696a6a312dd92821332385e5af7c01c421351`.

Production-default artifact hashes: agent-core DB `037f33261940b5cc4a60a082acbe5e6d771635b902925b0b6c84f851087e2983`,
controlplane DB `9a57b19ecac8807c2dd113c4f506427e2fc17894c9c8a808511af5e1adbcd558`,
stord DB `23d7496a74722da3d4f4c0df0e00fd37cec4c30a4b76f6e902823283be0d42dd`;
agent log `084efe8ab7dbb239b9a03771df46e403ff93e5edfd43e50b6bbc530be160f07c`,
controlplane log `1f65ebd7bcf041b161141a7b1d83959b6eb55b83788198e6492c0470a1cbbfca`,
nwd log `eb04c5a4b96b114d406d196c68c678c52da91688992c1727a85e8218c265771d`,
stord log `888eecb214394735c407ebd7596f49bc03669647d62f39c8b19a5bea1da5f1a7`.

## Live candidate defect: cross-resource `STALE_GENERATION`

Observed sequence on direct-kernel VM
`9cd8dd368951f79bbc320c30b1693d61` (owner VM created with boot mode
`direct_kernel`, kernel `6.8.0-147-generic`, boot-set digest
`sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`):

1. Non-empty firmware boot order refused HTTP 409
   `BOOT_ORDER_REQUIRES_FIRMWARE`
   (`non-empty boot order is unsupported for direct-kernel boot on vm
   ...; boot order requires firmware boot`). Empty boot-order clear succeeded
   (`UpdateBootOrder-aa6fe2e95cf3151cf8a706736dc6d55a`), persisting baseline
   sidecar `{"media":[],"boot_order":[],"base_disk_order":["3ddcc3e2dd9fc1d1556cae5254762773"]}`
   sha256 `138148ff1b07b5e21135a967754e95268a80b968d37855e5a3b9a27c2f16e61d`.
2. Ordinary storage attach accepted and succeeded
   (`AttachVolume-c87dd07d5f41ed6c3a2ca15e8b8e7baa`, generation
   `1798488160789` in CP operation request); ordinary storage detach accepted
   and succeeded (`DetachVolume-1b99bbc219005129e99a54c5a0ad43d4`, generation
   `1798488163028`). VM config disk order returned to the base disk id.
3. Direct-kernel ISO attach accepted HTTP 200 with task
   `AttachIsoMedia-4c81857ea302702285ef24d60679a02f` (CP request generation
   `1798488091686`, equal to the VM's unchanged `desired_generation`).
4. Task reached terminal `Stale` with typed error `STALE_GENERATION`:

   ```text
   agent refused a stale generation: attach_iso_media failed: code: 'The system
   is not in a state required for the operation's execution', message: "stale
   generation for vm 9cd8dd368951f79bbc320c30b1693d61: offered 1798488091686
   is below journaled 1798488163028"
   ```

   No CP `vm_media_desired_state` row, no sidecar media entry, and no ISO disk
   in `vm-config.json` were created.
5. Direct-kernel detach then returned HTTP 400 `BAD_REQUEST`
   `ISO media attachment 'iso-direct-1213' is not attached to vm
   9cd8dd368951f79bbc320c30b1693d61`.
6. Direct-kernel start succeeded (`StartVm-60a3b3b56af56edeca43b5c0f283d187`)
   without any ISO media in `vm-config.json`, sidecar, or CH argv
   (`ch-argv.txt` sha256
   `805363f7af369a5b2378d5e1a06b8e45fa13c56f6f3839005f3a70770c1b45d4`;
   `/api/v1/vm.info` running sha256
   `c8a6a69c9d1a35aa799ae94ef508b6bdf6afdc3abab6a952869fa1a27c308e77`).
7. Direct-kernel stop and delete succeeded (`StopVm`/delete task
   `c710a0488c8fa02e5938d484e64bb0fa`), removing sidecar and config with no CH
   residue.

Root-cause triage in candidate code (not patched):

- `crates/chv-agent-core/src/legacy_core_adapter.rs` `build_vm_intent`
  journals `legacy_generation: Some(desired_generation)` from
  `meta.desired_state_version`.
- `crates/cellhv-core-store/src/lib.rs` operation acceptance
  (`validate_operation_for_acceptance` / legacy-generation fence around lines
  1397-1428) selects `SELECT max(legacy_generation) FROM operations WHERE
  vm_id=?1` for any operation carrying `vm_id`, and rejects an offered
  generation below the journaled maximum.
- CP ordinary `AttachVolume`/`DetachVolume` operations allocate newer
  CP-timestamp generations and journal them under the VM id in Core
  operations, while CP media operations pass the VM's explicit
  `expected_generation` (`1798488091686`) without allocating a newer
  generation. The media operation is therefore fenced by a higher generation
  from an unrelated ordinary storage operation on the same VM.

Direct-kernel raw evidence hashes (under
`/tmp/opencode/qual-1213-wave8c-evidence/run-20261228T194838Z/direct-kernel/iso/`):

| Artifact | sha256 |
|---|---|
| `attach-plain.json` (HTTP 200) | `ceb6dc6e6a6a90614bcaa961cc46d49cbf17012febed3fc2bc5365f726b03216` |
| `attach-task.json` (`Stale`) | `14e58ac845c7b03c090ec402108e8bd8b6fc3489ec53e7d968386a5116128967` |
| `detach-plain.json` (HTTP 400) | `549b8eebc7fe35ca206050b4d6813c1b881938b365548d2527894c7b850308bc` |
| `boot-order-nonempty-refused.json` (HTTP 409) | `07f4cd971252033c6faceb56627067e6dccf64aad1f1e54a642a2b594ef4b5be` |
| `start-task.json` (`Succeeded`) | `40a21809e5be808ad8edceb7255eaf6e85c51d4d0da834d52d102e8d4d32be1c` |
| `ch-argv.txt` | `805363f7af369a5b2378d5e1a06b8e45fa13c56f6f3839005f3a70770c1b45d4` |
| `vm-info-running.json` | `c8a6a69c9d1a35aa799ae94ef508b6bdf6afdc3abab6a952869fa1a27c308e77` |
| `delete-task.json` | `6905085b02b86d17d0d736de4ccd6d093fc747e3bdd938e46c5eaf5cdb7337e3` |

Direct VM stopped/running config sha256
`ced1447dcd7e5f93c9edb959a6d74e76f28a3470a644e471f210596a44fc6bf0`,
sidecar sha256 `138148ff1b07b5e21135a967754e95268a80b968d37855e5a3b9a27c2f16e61d`
(both unchanged across the failed attach).

## Per-leg results (attempt 3)

### Passed live legs

- **Production-default online-volume refusal matrix:** PASS (13 probes;
  typed 501/400/409, only 13 failed audit rows, no state mutation; no
  `online-volume-*` advertised).
- **Production-default ISO media/boot-order refusal matrix:** PASS. Default-off
  attach/detach/boot-order refused 501 `FEATURE_UNAVAILABLE`; malformed
  `read_only=false`, missing/unsafe/duplicate/oversized ids, missing/null/
  non-array/non-string boot order, `expected_generation=0` all 400; no sidecar
  or operation journaling; capability advertisement unchanged; non-owner 403.
- **Registration/listing exclusion and validation:** PASS. Operator registration
  403; duplicate ISO registration 409 `CONFLICT`; malformed registration
  requests 400; admin registered plain and hybrid ISO fixtures; `POST
  /v1/images` list excludes both registered ISO rows while still listing
  ordinary disk images and total 1; audit row `image.iso_media_register`
  present.
- **Qualification-only capability injection and clean revert:** PASS. Base
  capabilities `["live-migration","live-migration.shared-storage",
  "live-migration.memory-stream-tls","hugepage-accounting"]`; enabled adds
  exactly `iso-media-attach` and `boot-order-ordering` (no online tokens);
  post-revert returns exact base `da2c66d427ef6b4daf87a3dac2ca893d60aeca9359fbb2f96f2c4ed9587c3a3a`
  and post-revert attach/boot-order 501 with no state changes beyond failed
  audit rows.
- **Owner stopped-VM ISO attach/detach/read-only raw disk/host file
  preservation:** PASS. `AttachIsoMedia-0bf9449855aa00568c490b99306d4dcc`
  succeeded; sidecar recorded `iso-qual-1213`; CLI show exposes media and
  semantics `next-boot configuration hint only; firmware-dependent; not a
  boot-success guarantee`; detach
  `DetachIsoMedia-c1168833c2b6ad54c9971803bc3d7ef9` succeeded; host
  `install.iso` persisted size 374784 mode 644 and sha256 unchanged
  `77aedfcb8dc8a0b47b1ac5601bbdcec371fa2db5ba4c284686a37ef1f316c17d`; fresh
  boot after detach saw no ISO (`boot_id=5537c4e6-538b-4a7a-bd76-31f37e6794ed`,
  `found=0`).
- **Real ISO9660 and ISO+UDF hybrid full-validator/attach/start/root record:**
  PASS. Plain guest scan: `dev=vdc ro=1 removable=0 ... sig=CD001 udf=none
  marker=CHV-ISO-MARKER-1213-PRESENT root_len=34 root_idlen=1 root_id=00`
  (boot id `c8861faf-ea11-4b21-8a20-560139969d0f`). Hybrid guest scan:
  `udf=NSR02 ... root_len=34 root_idlen=1 root_id=00` (boot id
  `c994ba15-c723-40d4-a054-a787cbf81dc7`, attach id `iso-hybrid-1213`).
  Evidence `guest-evidence.txt` sha256
  `e75d0cbbb7286cf29ed96924c373f28b57ae7c3de4f2bf2e0c033e59c13c2c16`.
- **Malformed/negative media validation matrix:** 17 invalid fixtures
  (`not-iso`, `small`, `subdir`, `symlink`, `outside`, `missing`, `bad-pvd`,
  `bad-udf-nsr`, `bad-udf-tea`, `bad-udf-anchor-{checksum,extent,location,tag}`,
  `root-id-{zero,nonzero}`, `old-fallback`, `truncated`) all terminally failed
  with `ISO_MEDIA_INVALID`; unregistered media attach 409; all left sidecar
  media empty. `negative-fixture-results.txt` sha256
  `7f43135938eead3113ef98e53896c0a33d01461b9192f3cf35ccd394f003138d`.
- **Unreadable media root-DAC probe:** attach succeeded as root (warning line
  716; `unreadable|Succeeded|root service bypasses mode 000 DAC (gap)`); read-
  only raw disk persisted and detach cleanup passed. Recorded as qualification
  environment limitation, not media validation failure.
- **Attachment-id collision and duplicate semantics:** PASS. ISO attach reusing
  storage attachment id refused 409 `CONFLICT`; NIC collision 409; duplicate
  ISO media registration 409; same attachment id/different path refused 400
  `BAD_REQUEST` with no new operation; same config duplicate accepted 200
  (`AttachIsoMedia-0bf9449855aa00568c490b99306d4dcc`, `Succeeded`,
  `duplicate-behavior.txt` sha256
  `3be876d3485408a25aa4714f80472bd595bf23535aa71392a04dd1627e22e284`) and
  left exactly one media row/disk/sidecar entry.
- **Stale generation, running-VM, unknown detach, authz, capacity/eligibility:**
  PASS. Stale attach 409 `CONFLICT`; unknown detach 400 and no new operation;
  running VM attach/detach/boot-order 409 `VM_NOT_STOPPED`; non-owner
  attach/detach/boot-order 403 `FORBIDDEN`; volume capacity `0` and over-64-TiB
  400; operator volume self-create succeeds and stamps `owner_id`; bidirectional
  non-owner volume mutate 403 and no journaling; boot-order replay idempotent
  same task/no new op, mismatched `operation_id` reuse 409 `CONFLICT`, duplicate
  and unknown/network ids 400 `BAD_REQUEST`, stale boot-order generation 409.
- **Empty boot-order clear / create-time baseline restore:** PASS on firmware VM
  and ordinary-storage test. Clearing restored `vm-config.json` sha256
  `2e7be1b81ae25e134202567e9b9cdaac3ffc58fe3352184daf751f739c325c8d` and
  baseline disk id order `ad35cb11f3d92c8cb89a81e3bcacbbba`; sidecar boot_order
  empty.
- **Non-empty boot-order persistence/start/respawn:** PASS on firmware VM.
  Boot order `["iso-qual-1213","ad35cb11f3d92c8cb89a81e3bcacbbba"]` persisted in
  CP/sidecar/vm-config; start boot id `ec3c9845-a11c-49fa-be25-791056f9b4af`
  saw media as `vda` with `sig=CD001 udf=none ... root_id=00`; vm-config bytes
  unchanged across boot (`54ff0a6d24387a410796778d5d44d5835272a39bdf35fedb18e73bba58844218`).
  Hardening respawn with two media and media-first order started and saw ISO
  (`f8d1d4bb-b96e-4777-90b7-69c2f2166ef2`, found=1).
- **Ordinary storage attach/detach coordination with sidecar + start/respawn:**
  PASS. Data volume `fb3ab2bc5aa70b12be0e40e22f05953f` created
  (`24172bd3d756a8a71441ab609a2184be`), attached
  (`AttachVolume-32f77fecd9b36f20e50fa603fc24e6ae` succeeded), vm-config disk
  order and sidecar `base_disk_order` appended with media staying empty; start
  boot id `fb1a7ec4-8251-4350-a1db-9ca40a310661`; admin set storage-first boot
  order (`UpdateBootOrder-30ccc2c9e8cec0f0ffcb8bf709a6d1d2`); storage detach
  while referenced refused HTTP 400 `BAD_REQUEST` with
  `STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER` before mutation/journal/version
  (operations, VM desired, volume desired, config, sidecar, backing stat/sha
  `080acf35a507ac9849cfcba47dc2ad83e01b75663a516279c8b9d243b719643e`, stord
  sessions, audit outbox all unchanged; only one failed `volume.mutate` audit
  row with empty operation id); clear boot order restored baseline with data
  disk; detach then succeeded
  (`DetachVolume-29774747f386674b6a4fd769ea085991`); backing preserved; start
  after detach boot id `f09a672b-5849-4908-a69d-942517852ba0`; sidecar/config
  restored baseline hashes.
- **Start/respawn tamper/fail-closed probes:** PASS in product behavior for all
  8 alive-VMM and 8 dead-VMM probes (swapped paths, symlink parent, replaced
  fixture, malformed sidecar, symlink sidecar, boot-order duplicate, unknown,
  wrong order). Alive VMM remained same PID 8179 and terminal CH state `Created`
  across clean shutdown/reboot; tampered starts failed closed with
  `ISO_MEDIA_INVALID` or `INVALID_REQUEST`, no new guest marker, VMM alive state
  unchanged, files/fixtures restored byte-for-byte. Dead-VMM probes failed
  closed with no CH residue; the two harness normalization false FAILs
  (swapped-paths console empty-string/marker compare) do not change the
  fail-closed result. Clean shutdown and dead recovery passed.
- **Sidecar lifecycle hygiene:** PASS. `delete_vm` removed sidecar and config
  for direct VM; no CH residue.
- **Firmware boot-order behavioral observation:** media-first persisted order
  was present and guest scanned ISO as `vda` (`boot_id=ec3c9845-...`, marker
  present), while OS booted from the base disk. Because the ISO is a
  non-bootable marker fixture and serial console does not expose firmware
  boot-device selection, this does **not** prove firmware honored the ordering
  hint; recorded as a gap in
  `firmware-boot-order-observation.txt` sha256
  `48620d7f754ffe59d81a7cb888d11a175613a07c6c547ec5db00b320af1d00a4`.

### Failed or not-qualified legs

- **Direct-kernel ISO attach after ordinary storage attach/detach:** FAIL live
  (`STALE_GENERATION`, task `AttachIsoMedia-4c81857ea302702285ef24d60679a02f`).
  Because candidate BFF/CP attach has no attach-time direct-kernel refusal,
  the operation was accepted and then failed at Core admission; persisted
  media/sidecar/config media state was not applied. Direct-kernel detach
  cascade then failed 400 not attached. This is the live blocking defect.
- **Lower-level direct-kernel persisted-process `UpdateBootOrder` refusal:**
  Not reachable through the HTTP surface; BFF refuses non-empty boot order
  409 `BOOT_ORDER_REQUIRES_FIRMWARE`. Candidate Core/runtime/persisted-process
  `BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED` remains unit/runtime-test-only (gap).
- **Direct-VM sidecar baseline expectation in harness:** 3 harness assertion
  failures due to expecting no sidecar after empty boot-order clear; actual
  candidate sidecar behavior is disclosed above. Remaining harness bug not
  fixed after stop; does not mask the live defect.
- **Dead-tamper swapped-paths normalization:** 2 harness assertion failures;
  product fail-closed behavior passed. Remaining harness bug not fixed after
  stop.

## Attempt 3 state and database hashes

- CP DB `/tmp/opencode/qual-1213-wave8c-evidence/run-20261228T194838Z/db/controlplane.db`
  sha256 `a81f7b9aa507f4a6a81a967bd3037c28e325dfcad1962d3cc14c34ee8ccb9556`
- Core DB `db/core.db` sha256
  `af384adbba5197ef394c5c38937aa7eb0cf9e38d51e598ec57f2228be5d3cbb1`
- stord DB `db/stord.db` sha256
  `b15fa5d8a813cc9fdcc9fcc6c098fc735185722bb684c53f4ec24399eab4b25c`
- Agent log `logs/agent.log` sha256
  `8a9c22fc48135ed60ed798cb411ca19942b6d3cfbd5fb059539dae45634c3f62`
- CP log `logs/controlplane.log` sha256
  `7675745a60c9c6853a7ba9a7be8fb0d648182b0288e60a450b036591c3755a58`
- nwd log `logs/nwd.log` sha256
  `276921dcd0f86a0ab17dd92e551283e761f3f4e39af50358539a71d99bdf877e`
- stord log `logs/stord.log` sha256
  `4e9dccc9d63575b4f86ad2fc0112b3c6cec9556bdb10f6b642c3d5e8750f38d0`
- `ids.txt` sha256
  `68dd76d0ae71ec7bb40e7b0448b070fbcf54ab56fd85c2523a0c5125ad3476ca`;
  `result.txt` sha256
  `dbf7404b6bd01d942205c70485979b5c35ca3c0376d04a7e1a983d01be0446e9`;
  `db/controlplane-queries.txt` sha256
  `aa3b76b604f3ac2ce0fff7ebd3c46961d92f070376f876ad5540612624fc9302`;
  `db/backing-stat-sha256.txt` sha256
  `3d4a201ff97f0f4e066c7511fa7629394590ce7736d41b92a8a110cfbd8b26db`.

Key attempt 3 IDs:

```text
VM_ID=2558306dc7b751ce7a5b5d310bc6a370
create_task=251da49367014b7ff9984d57de9527e4
ISO_IMAGE_ID=e3ce5dcef028b66afc27ffdf47705314
VOLUME_ID=ad35cb11f3d92c8cb89a81e3bcacbbba
BASELINE_DISK_ORDER=ad35cb11f3d92c8cb89a81e3bcacbbba
BASELINE_CONFIG_SHA=2e7be1b81ae25e134202567e9b9cdaac3ffc58fe3352184daf751f739c325c8d
ATTACH_ID=iso-qual-1213
ATTACH_TASK=AttachIsoMedia-0bf9449855aa00568c490b99306d4dcc
BOOT_OP=qual-boot-order-1213
BOOT_TASK=UpdateBootOrder-ead18aa3132a179c7415f504eeca8c46
ORDER_MEDIA_FIRST=["iso-qual-1213","ad35cb11f3d92c8cb89a81e3bcacbbba"]
DETACH_TASK=DetachIsoMedia-c1168833c2b6ad54c9971803bc3d7ef9
DATA_VOL_ID=fb3ab2bc5aa70b12be0e40e22f05953f
DATA_VOL_TASK=24172bd3d756a8a71441ab609a2184be
DATA_BACKING=/var/lib/chv-qual/deployments/chv-qual-vtIhpz/stord/fb3ab2bc5aa70b12be0e40e22f05953f.img
DATA_BACKING_SHA=080acf35a507ac9849cfcba47dc2ad83e01b75663a516279c8b9d243b719643e
OTHER_VOL_ID=21a03e86d5993544d647207807bf9d8e
OTHER_VOL_TASK=7f8e6e7ca0cfcacc63ade587c16301dc
DIRECT_IMAGE_ID=fef3fade0cb32ba40a0522c8a0f1a0b3
DIRECT_VM_ID=9cd8dd368951f79bbc320c30b1693d61
DIRECT_VM_TASK=bcb1056221d3af2480026a77b9ab02c3
```

Sidecar/config state hashes:

| State | `vm-media-state.json` sha256 | `vm-config.json` sha256 |
|---|---|---|
| `baseline` | (absent) | `2e7be1b81ae25e134202567e9b9cdaac3ffc58fe3352184daf751f739c325c8d` |
| `attached-stopped` | `00f9262a1a51c4fbe5ede047dfb155dfa07300defc6e33f731d1ebe5bd65bbbe` | `00360e7e8d62910fe2a5b8ea25110c0aa05c0c30707cca9c8a0b9c1108c35edc` |
| `boot-order-set-stopped` | `b03ab234d97260657105ea294d303f3b54a393a4be059607538baefd90d077b9` | `54ff0a6d24387a410796778d5d44d5835272a39bdf35fedb18e73bba58844218` |
| `detached-stopped` | `9b0d0e015c3a73ae16e6476a239df0df1cccae4b4df00b2c78e8a129e4abc846` | `2e7be1b81ae25e134202567e9b9cdaac3ffc58fe3352184daf751f739c325c8d` |
| `ordinary-storage-attached-stopped` | `e4f28f9262a9622ed15dd52619955a991e4706181685b071c2291b4886962334` | `6f391a8bf4533d3d40f8dcf794750dcc43216e75a27aab55695608c675fac3f2` |
| `ordinary-storage-detached-stopped` | `9b0d0e015c3a73ae16e6476a239df0df1cccae4b4df00b2c78e8a129e4abc846` | `2e7be1b81ae25e134202567e9b9cdaac3ffc58fe3352184daf751f739c325c8d` |
| `hardening-boot-order-respawn-running` | `aaca281e0338011789dd6c23977e2cad1d147c9badeb0457c2b94b0ea0c0461c` | (see archive `states/`) |
| `hardening-dead-recovery-stopped` | `aaca281e0338011789dd6c23977e2cad1d147c9badeb0457c2b94b0ea0c0461c` | (see archive `states/`) |
| `direct-kernel-iso-stopped` | `138148ff1b07b5e21135a967754e95268a80b968d37855e5a3b9a27c2f16e61d` | `ced1447dcd7e5f93c9edb959a6d74e76f28a3470a644e471f210596a44fc6bf0` |
| `direct-kernel-iso-running` | `138148ff1b07b5e21135a967754e95268a80b968d37855e5a3b9a27c2f16e61d` | `ced1447dcd7e5f93c9edb959a6d74e76f28a3470a644e471f210596a44fc6bf0` |

Capability injector log `cap-injector.log` sha256
`84fecd1050d09910f91ffec74c63eb9e39c93244c92624934086df5dca1e9609`;
enabled capabilities sha256
`28d89c2f856213d415a7d2f7eec631332192a2ffa4a2246de1e4d72cd6728eb0`;
post-revert capabilities sha256
`da2c66d427ef6b4daf87a3dac2ca893d60aeca9359fbb2f96f2c4ed9587c3a3a`.
`cap-injector.log` records flag on `2026-12-28T19:49:47Z` and off
`2026-12-28T20:04:01Z`.

Attempt 3 CP audit counts:

```text
image.iso_media_register success=20 failed=15 denied=1
vm.iso_media_attach       success=24 failed=21 denied=2
vm.iso_media_detach       success=5  failed=9  denied=2
vm.update_boot_order      success=8  failed=19 denied=2
volume.create             success=3  failed=2
volume.mutate             success=4  failed=14 denied=2
vm.mutate                 success=40
```

## Gaps, explicit non-claims, and follow-up

1. **#1213 is not qualified and remains open.** The cross-resource
   `STALE_GENERATION` defect after ordinary storage attach/detach on a VM must
   be fixed in a separate implementation slice and requalified. No candidate
   source was patched here, and no workaround was applied.
2. **Firmware boot-order behavioral proof is not claimed.** The non-bootable
   marker ISO and serial console prove media presence/read and persisted
   ordering, not that firmware honored the boot-order hint before falling
   through to the OS disk.
3. **Root-DAC unreadability is not enforceable in this root-run environment.**
   `unreadable.iso` (mode 000) attached successfully; this is an environment
   limitation, not evidence that DAC-unreadable media would be accepted by a
   non-root runtime.
4. **Explicit online volume attachment-id enablement and durable attach
   correlation resolution are not live-injected.** Production-default binaries
   refuse `online=true` with typed 501 `FEATURE_UNAVAILABLE` before journaling;
   the enablement flag is default-false with no live config/env hook in this
   harness. Online attachment-id resolution (including malformed/dangling
   fail-closed) remains unit-test coverage only.
5. **Create-time boot-order/media parity and sidecar `Ambiguous`/inspect-required
   ambiguity are unit-only.** Create-time sidecar write/readback failure
   injection was not live-reachable in this harness. Clearing boot order
   restored the captured create-time baseline live; create-time media/boot
   request parity and ambiguity resolution are not claimed live.
6. **Direct-kernel lower-level runtime `UpdateBootOrder` refusal** is not
   reachable through the HTTP surface because BFF refuses non-empty boot order
   with 409 `BOOT_ORDER_REQUIRES_FIRMWARE`; Core/runtime persisted-process
   `BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED` remains unit/runtime-test-only.
7. **Tamper/fail-closed coverage is targeted, not exhaustive.** Alive-VMM and
   dead-VMM probes covered the enumerated tamper cases and restored files
   byte-for-byte; this is not a claim that every possible hostile filesystem
   state is enumerated.
8. **No production token enablement, advertisement, UI/browser qualification,
   ATAPI/CD-ROM/eject behavior, cloud-init editing, or O4 claim.** Qualification
   uses chvctl, BFF HTTP, CP lifecycle, agent runtime, guest scan, DB/audit
   rows, and persisted files; media is a read-only raw virtio block disk.
9. **Qualification-only harness adaptations** (deploy `media_roots`, private
   mount/network wrapper with loopback, DB-only two-token injector) were used
   only in the isolated lab and are disclosed above; none is committed to this
   evidence branch.

## Teardown and host comparison

- Attempt 3 teardown passed no-cloud-hypervisor-process, no-new-nwd-journal,
  no-new-host-link, no-new-CHV-network-namespace, no-new-nft-table, and
  no-nwd-dnsmasq checks; it preserved the failed deployment directory for
  post-mortem (the archived copy is under
  `/tmp/opencode/qual-1213-wave8c-failed-run3/`, and the preserved copy inside
  the isolated active root was removed after archiving).
- Cleanup removed temporary harness `__pycache__`, removed the duplicate
  isolated-root failed deployment copy, verified no capability flag and no lab
  CHV/cap-injector processes, no `/tmp/opencode/qual-1213-wave8c` mountinfo
  entries, and `/var/lib/chv-qual/deployments` contains only pre-existing
  Dec 27 directories.
- Host guard snapshots: before `/tmp/opencode/qual-1213-wave8c-host-before.txt`
  sha256 `f7bbd4ae8702c90dcfd4d04a4cea730fbaffe3ddfa23d006332d03c63ca420da`
  (captured `2026-12-28T18:32:51Z`); after
  `/tmp/opencode/qual-1213-wave8c-host-after.txt` sha256
  `e094f74038f69d3335dfb5c3dd9a32300c55d3a7ea640a2c5d0e3e777341ef46`
  (captured `2026-12-28T20:07:26Z`); guard script
  `/tmp/opencode/qual-1213-wave8c-host-guard.sh`.
  Diff shows only the captured timestamp and host-service-driven DB/monitoring
  file activity; host CHV service PIDs `3566934`/`3566941`/`3566943`/`3567059`
  and start times unchanged, pre-existing lab CH PIDs
  `1426518`/`1426521`/`1426525` unchanged, pre-existing fake-CH python test
  PIDs unchanged, no new host Cloud Hypervisor processes, and no lab namespace
  mounts. Pre-existing host netns `ns-4f10802abc15edcfcb37d5d076d7afcb`, nft
  table `inet chv-4f10802abc15edcfcb37d5d076d7afcb`, and Dec 27
  `/var/lib/chv-qual/deployments/chv-*` directories were untouched.
