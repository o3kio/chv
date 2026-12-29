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

# Wave 8d addendum: post-PR #1330 requalification (PASS)

**Date:** 2026-12-28
**Issue:** #1213 (ISO/CD-ROM media attachment and firmware boot-order ordering)
**Candidate:** `e8c281ae1fde6d1a1d0a696dbc98c8b095df344c` (tree
`6993b16134b1d98073f9994760c6fe9346c20c53`, branch
`evidence/1213-iso-media-boot-order-requal-wave8d`, equal to `origin/main`)
**Fix provenance:** PR #1330 merge
`18e0720d57e16e0701fa5d3b658315cc793e61e1` (tree
`8ea925a8145ff4d7c01a07f46d9ad3ed01b6de4f`, parents
`b8065271658a98148b06ebbb816dd452e4004fd4` and
`ae3749ff00b24d10998482adad70527a6561cefc`), containing fix commit
`ae3749ff00b24d10998482adad70527a6561cefc` ("fix: separate media operation
generation from expected generation").

## Status and outcome

**PASSED live requalification.** The prior Wave 8c failed section above is
preserved unchanged as historical evidence of the cross-resource
`STALE_GENERATION` defect before PR #1330. This Wave 8d addendum requalifies
the same nested-KVM L7 matrix on candidate `e8c281ae`, which includes PR #1330
(`ae3749ff` confirmed as an ancestor).

No candidate source was patched or worked around. Source worktree
`/tmp/opencode/chv-wave8-1213-qual2` remained clean and read-only before and
after both attempts. Capability tokens `iso-media-attach` and
`boot-order-ordering` remained default-off and unadvertised before injection;
they were enabled only through the disclosed isolated DB-only qualification
injector and reverted to the exact base capability hash before final probes.

Two qualification attempts were executed in Wave 8d:

1. **Attempt 1** (`22:43:06Z`–`22:58:24Z`): production-default gate PASS; the
   candidate fixed-defect direct-kernel attach/detach/empty boot-order flows
   succeeded, but four harness assertions failed (non-owner operation-count
   baseline and three stale-message literal substring checks) plus the known
   root-DAC warning. Preserved for disclosure; see below.
2. **Attempt 2** (`23:00:22Z`–`23:15:46Z`): **PASS** — 1280 PASS, 0 FAIL, 0
   ERROR, 1 WARN (known `unreadable.iso` root-DAC bypass). `prod_gate_rc=0`,
   `iso_media_rc=0`, `scenario_rc=0`, `qual_errors=0`, `qual_warnings=1`.

## Candidate build, environment, and provenance

- Candidate source worktree `/tmp/opencode/chv-wave8-1213-qual2`, branch
  `evidence/1213-iso-media-boot-order-requal-wave8d`, HEAD and `origin/main`
  both `e8c281ae1fde6d1a1d0a696dbc98c8b095df344c`; clean before and after.
- Production-default binaries were built from an exact detached candidate
  worktree `/tmp/opencode/qual-1213-wave8d-build` (HEAD `e8c281ae`, tree
  `6993b16134b1d98073f9994760c6fe9346c20c53`) with target dir
  `/tmp/opencode/qual-1213-wave8d-target`:

  ```text
  cd /tmp/opencode/qual-1213-wave8d-build && \
    CARGO_TARGET_DIR=/tmp/opencode/qual-1213-wave8d-target \
    cargo build --release --workspace
  ```

  Build log `/tmp/opencode/qual-1213-wave8d-build.log` sha256
  `4311166d9bfb410db08288a25421b9f6901b3507b26b9e327219ccfe3aceab07`,
  `rc=0`; only build-worktree diff `M Cargo.lock` (non-`--locked` release
  build). Provenance `/tmp/opencode/qual-1213-wave8d-provenance.txt` sha256
  `6d15449707e5273339f1d3f917664b3aa19593e74e7402f10f224f3a02c32852`.
- Toolchain: `rustc 1.98.1 (48a229cea 2026-09-01)`, `cargo 1.98.1
  (797e8a9bc 2026-08-05)`.
- Host: `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC
  Wed Dec  2 12:32:28 UTC 2026 x86_64`; direct-kernel guest release
  `6.8.0-147-generic`.
- Hypervisor: `/usr/local/bin/cloud-hypervisor`, Cloud Hypervisor `v53.0`,
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.

Staged production-default binary hashes (under
`/tmp/opencode/qual-1213-wave8d-root/bin/`):

| Artifact | sha256 |
|---|---|
| `chv-agent` | `dfc3c43f2a688387b8f8cede85d5fa62c2b1ede02402df58ef570ec0e044081b` |
| `chv-controlplane` | `1ae20542c870e82022beb3631c5089a631f844ba370ce45413caa2f7eaccb218` |
| `chv-nwd` | `ccfb5740f230e0d6e5169a7500978bf4570ddc2c7506bf435f8a2cef765d71fc` |
| `chv-stord` | `5198fab809891c5d61dc7bf584d17e0f418a8a9222bfa591e6ca02485e17c1ba` |
| `chvctl` | `76edd45465c9d24603dbe03cb86fbb8d1935de244b756e5078167901b36f29a8` |

Fixture hashes (same manifest file
`/tmp/opencode/qual-1213-wave8d-fixture-hashes.txt` sha256
`25f83163ae2ba91bb2befbbea87f0c9c6fda73fb0387501fd7867d2492290701`):

| Fixture | sha256 |
|---|---|
| `hypervisor-fw` | `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| `images/noble-server-cloudimg-amd64.img` | `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9` |
| `images/ubuntu-noble-direct.raw` | `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584` |
| `media-1213/install.iso` (and `outside-media-1213.iso`) | `77aedfcb8dc8a0b47b1ac5601bbdcec371fa2db5ba4c284686a37ef1f316c17d` |
| `media-1213/install-udf.iso` | `1bd56ca962e1038848e4f4b1a9f5aa4700f56efdbb52bf68878b8ce57ed3b2c9` |
| `media-1213/not-iso.bin` | `1da1303b1074be2e54057ec9a050e4f4f7d902a19bde1519f9eb23e33f16fc2d` |
| `media-1213/small.iso` | `359daae12bca832c30acd621d5104f7e556b7a41f1e81ad6c75644df2567744e` |
| `media-1213/empty.iso` | absent |

## Qualification-only harness adaptations (disclosed)

All harness files remain outside the repository under
`/tmp/opencode/qual-1213-wave8d*`. Candidate source was not modified.

- `deploy.sh` differs from candidate
  `scripts/integration/qual/deploy.sh` (sha256
  `a728a9ae7a8207370bac048d1ac5430c6351ab73f8f4373146bcb3417b61390a`) only
  by adding `media_roots = ["/var/lib/chv-qual/media-1213"]` to the agent
  config.
- `launch.sh` makes mount propagation private and bind-mounts isolated
  `/run`, `/var/lib/chv`, and `/var/lib/chv-qual`, then brings up loopback
  inside the private netns.
- `cap_injector.py` is DB-only SQLite against the isolated CP DB, limited to
  adding/stripping exactly `iso-media-attach` and `boot-order-ordering`; it
  exits via `os._exit` on signals and never checkpoints or removes WAL
  sidecars. Control flag `/tmp/opencode/qual-1213-wave8d-cap-enabled` was
  removed and the injector stopped before final post-revert probes.
- Fresh real ISO9660 and ISO+UDF hybrid fixtures plus malformed negatives and
  guest probe were staged by the harness.

Final harness hashes (attempt 2):

| Script | sha256 |
|---|---|
| `deploy.sh` | `05c6e8355f542a7c010f94ebe890b72daab73a363a4bc98d0018d6aea615bb9f` |
| `launch.sh` | `1d84d4165056a91558354fd6305ab9f72bb6ac82a61dc88ccd008bf6726eafa0` |
| `lib.sh` (identical to candidate) | `941a2729a09a835d031a814b0cb91ce7c138ec949b0ef9f069befec44ecb68d7` |
| `helpers.py` | `9f0e1be075e017d5068e220103a8b378dfb235ccfa501e86ea32e654d6ff873b` |
| `cap_injector.py` | `c4050a473410731bece1385d199d919b69cadd6f41353562891bfffb9e0fe091` |
| `host-guard.sh` | `56d5e06fa280096529c9561a16e4460ae007a2ff79cf6059a29985c1ddb8000b` |
| `user-data.yaml` | `9d2a0b9cf4541dafcd352d04b5365171e6c2bb7b8bc57be79606075b332c9982` |
| `prod-gate.sh` | `4529e914db1686d9d092972d4e138ad75e968949998f11c3f20953c7432aee5a` |
| `iso-media.sh` (attempt 2, fixed after attempt 1) | `cf606dfee6325df815b89c5191b6c03aee4da2c42e133788c69956cdddc7aaa0` |
| `run-all.sh` | `096fa2196a3f8eea28ad5d284c0c32892537da96c589e0e139bb3d14cb4a5ef9` |

Attempt 1 `iso-media.sh` hash was
`ae79d9a0d64cc5c3705794b96f703a135ee4dbc62985d146572b202d827a468c`
(recorded in `/tmp/opencode/qual-1213-wave8d-attempt1-fixture-hashes.txt`
sha256 `11dffb593a9ff09a528b1172279835e0b245f7becd6bdac6286961d20cfe39a1`).
Only `iso-media.sh` changed between attempts (harness assertions only).

## Executed commands and archives

Outer invocation form used for attempt 2 (attempt 1 used the identical
command with fresh isolated runtime dirs archived between attempts):

```text
GUEST_IMAGE=noble-server-cloudimg-amd64.img \
QUAL_REPO=/tmp/opencode/chv-wave8-1213-qual2 \
unshare --mount --propagation private --net --pid --fork --mount-proc \
  /tmp/opencode/qual-1213-wave8d/launch.sh \
  bash -c 'cd /tmp/opencode/chv-wave8-1213-qual2 && \
    REPO_ROOT_OVERRIDE=/tmp/opencode/chv-wave8-1213-qual2 \
    QUAL_REPO=/tmp/opencode/chv-wave8-1213-qual2 \
    bash /tmp/opencode/qual-1213-wave8d/deploy.sh \
      --binary-dir /var/lib/chv-qual/bin \
      --exec /tmp/opencode/qual-1213-wave8d/run-all.sh'
```

`run-all.sh` runs `prod-gate.sh` first, then `iso-media.sh`, under one
isolated deployment.

Attempt 2 combined result
`/tmp/opencode/qual-1213-wave8d-run-all-result.txt` sha256
`31fd2b70c696822030399e804819c3f87a52328ea38c40110710d2def8dc520d`:

```text
start_utc=2026-12-28T23:00:22Z
end_utc=2026-12-28T23:15:46Z
prod_gate_rc=0
iso_media_rc=0
```

Attempt 2 archives:

- Full live log `/tmp/opencode/qual-1213-wave8d-attempt2-live.log` sha256
  `6c240a7485d0d1ad0e70c67dfba0706b28d6dc1b0db63c1268f5a0e2e1bb564f`
  (1280 PASS, 0 FAIL, 1 WARN; `OUTER_RC=0`).
- Evidence archive `/tmp/opencode/qual-1213-wave8d-evidence/run-20261228T230028Z/`
  (1270 files, 11 MiB); `result.txt` sha256
  `80c99edbcc36c20bdc52ad88b7445d64bc731d43d3c0289a4d403b664a25aa05`
  (`scenario_rc=0`, `qual_errors=0`, `qual_warnings=1`, finished
  `2026-12-28T23:15:46Z`).
- Production-default artifacts
  `/tmp/opencode/qual-1213-wave8d-prod-artifacts/prod-20261228T230022Z/`
  (102 files, 2.2 MiB; `scenario-rc.txt` `0`; `state/probe-summary.json`
  sha256 `afafbf041e23fa5414702cfb692cfa0856b7199ddbe8e7e2f8a724ab80a3ae72`).

Attempt 1 archives (disclosed failures, preserved):

- Evidence `/tmp/opencode/qual-1213-wave8d-evidence/run-20261228T224312Z/`
  (1272 files, 11 MiB), `result.txt` sha256
  `d73f9b0229df55aafa4f549990a0a136b217e49c44b2731b671bbf061f0b42a4`
  (`scenario_rc=1`, `qual_errors=4`, `qual_warnings=1`, finished
  `2026-12-28T22:58:24Z`).
- Live log `/tmp/opencode/qual-1213-wave8d-attempt1-live.log` sha256
  `b17e2187018a64a64b5cf84cadc732c5b5e7792a06b36dc3b9534081a8e9a81c`;
  run-all result `/tmp/opencode/qual-1213-wave8d-attempt1-run-all-result.txt`
  sha256 `1797d35766b9138a6bcd0fb630dd7db18999d90cdee6efd01367448f39bdd962`
  (`start_utc=2026-12-28T22:43:06Z`, `end_utc=2026-12-28T22:58:24Z`,
  `prod_gate_rc=0`, `iso_media_rc=1`).
- Production-default artifacts
  `/tmp/opencode/qual-1213-wave8d-prod-artifacts/prod-20261228T224306Z/`
  (`state/probe-summary.json` sha256
  `61d89727f69406c9089c8f46413bf6dc9f67a623cfc6f9e8310fedcf9e0910e8`).
- Isolated runtime dirs `/tmp/opencode/qual-1213-wave8d-attempt1-run` and
  `/tmp/opencode/qual-1213-wave8d-attempt1-varlibchv`; preserved failed
  deployment `/tmp/opencode/qual-1213-wave8d-root/deployments/chv-qual-failed-chv-qual-LAYOYD`
  (5.2 GiB) only under the isolated root.
- Final isolated runtime dirs `/tmp/opencode/qual-1213-wave8d-run` and
  `/tmp/opencode/qual-1213-wave8d-varlibchv` contain only baseline runtime
  files after clean teardown.

### Attempt 1 disclosed harness-only failures

Attempt 1's production-default gate passed and the candidate fixed-defect
direct-kernel operations completed, but the scenario reported
`qual_errors=4` (plus two outer deploy wrapper FAIL lines for non-zero
scenario exit and preserved post-mortem dir) and one root-DAC warning:

1. Non-owner operation-count baseline asserted 4 but observed 5. Under PR
   #1330, the same-config duplicate `AttachIsoMedia` without an explicit
   `operation_id` legitimately journaled a second auto-dispatch generation;
   exact `operation_id` replay remained idempotent with a single media row,
   disk, and sidecar. Harness baseline was corrected.
2. Three direct-kernel stale-response checks searched for literal
   `expected_generation`, but the BFF message wording is `stale generation
   for vm <id>: expected <n>, current <m>`. The actual responses were valid
   409 `CONFLICT` stale-generation refusals before journaling/mutation; the
   harness assertion was corrected.
3. Known root-DAC warning for `unreadable.iso` (mode 000) remained.

These were harness assertion defects, not candidate defects; no candidate
source was changed. Attempt 2 with corrected `iso-media.sh` passed all
assertions.

## Production-default gate result (PASS)

Attempt 2 `prod-20261228T230022Z` ran 13 probes before capability injection:

| Probe | Result |
|---|---|
| `online-resize-valid`, `online-resize-nonexistent-volume`, `online-attach-valid`, `online-attach-nonexistent-volume` | HTTP 501 `FEATURE_UNAVAILABLE` before journaling (`online-volume-resize` / `online-volume-attach` disabled and unadvertised) |
| `malformed-type-online`, `missing-generation-core-resize`, `online-attach-derived-attachment`, `online-attach-missing-vm`, `online-field-on-detach`, `online-resize-attachment-without-online`, `online-resize-missing-attachment`, `online-resize-unsafe-attachment` | HTTP 400 `BAD_REQUEST` with typed validation messages |
| `stale-generation-offline-resize` | HTTP 409 `CONFLICT`; `expected_generation 999 does not match volume 99572e3647e78e0ba0a0c27eba6dc1d9 current generation 1` |

State diffs: audit log grew `5 -> 18` with exactly 13 new failed
`volume.mutate` audit rows (8×400, 1×409, 4×501); zero-byte diffs in
capabilities, operations, volume desired/observed state, backing stat/sha256,
stord sessions, and audit outbox. `volume.create` returned HTTP 200; volume id
`99572e3647e78e0ba0a0c27eba6dc1d9`, backing sha256
`3b6a07d0d404fab4e23b6d34bc6696a6a312dd92821332385e5af7c01c421351`.
`before-capabilities.txt` and `after-capabilities.txt` are identical (sha256
`7410e00e6c0d64a802974b61af73c94815935be4945965f3cde4b9c556d585c0`),
containing only the base tokens and no media/boot/online-volume tokens.

Attempt 2 production-default artifact hashes:

| Artifact | sha256 |
|---|---|
| `db/agent-core.db` | `7732dd610bd3635d825dd5aee0dbeee331307a64b2884527c107e6da2cc1cab3` |
| `db/controlplane.db` | `d173b3936732b440da6698ea7a2a5583b04a9974ef2079a35bcf7f4d50f5e90e` |
| `db/stord-stord.db` | `d2b90e2a8c4b6e810f5ad6724809b9e8299703b5c297a83cb6ea44a4cd18c6ae` |
| `logs/agent.log` | `0d68bd5c517b6f230aa28cafc99584c7c4ebd0e60d4e9ddb994c603925db0109` |
| `logs/controlplane.log` | `24495bf3b763fe6e64f170c855134ba405daead0d7468361340de481546b0179` |
| `logs/nwd.log` | `90014cd51ad46063c963cc1e4c03bfa829b9465d06250ee160198173a34a6de0` |
| `logs/stord.log` | `603ec9b62180c40b7d29c0a7658a7affcaf3d5807fcd1edd38a3af60df02b59a` |

## Capability injection and revert (PASS)

- Base capabilities before enable (`capabilities-base-before-enable.json`)
  sha256 `da2c66d427ef6b4daf87a3dac2ca893d60aeca9359fbb2f96f2c4ed9587c3a3a`:
  `["live-migration","live-migration.shared-storage","live-migration.memory-stream-tls","hugepage-accounting"]`.
- Enabled capabilities (`capabilities-enabled.json`) sha256
  `28d89c2f856213d415a7d2f7eec631332192a2ffa4a2246de1e4d72cd6728eb0`:
  adds exactly `iso-media-attach` and `boot-order-ordering`.
- Post-revert capabilities (`capabilities-post-revert.json`) sha256
  `da2c66d427ef6b4daf87a3dac2ca893d60aeca9359fbb2f96f2c4ed9587c3a3a`:
  exact base token list, byte-equal to pre-enable.
- `cap-injector.log` sha256
  `f4c6f48cd70ab9ae3cdd8ab92fc16292d76f30b13159fce66273faa5e8a9f7e2`:
  flag on `2026-12-28T23:01:26Z`, off `2026-12-28T23:15:45Z`.
- Post-revert probes for attach/detach/boot-order refused HTTP 501
  `FEATURE_UNAVAILABLE`; only 3 new failed 501 audit rows with empty
  operation_id; operations table, VM desired state, vm-config, media sidecar,
  media desired rows (0), and audit outbox (116) unchanged. Injector process
  stopped and control flag removed; no injector residue.

## Critical fixed-defect evidence: direct-kernel after ordinary storage

Main direct-kernel VM `51f85979be1a4358e1e3a984ab2da8a0` (boot mode
`direct_kernel`, kernel release `6.8.0-147-generic`, boot-set digest
`sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`)
was exercised in this order:

1. Non-empty boot order refused HTTP 409 `BOOT_ORDER_REQUIRES_FIRMWARE` and
   journaled no operation (both before and after media attach). A permitted
   empty boot-order clear succeeded and persisted baseline sidecar with empty
   `media`/`boot_order` and baseline `base_disk_order`.
2. Ordinary storage `AttachVolume` and `DetachVolume` on the same VM both
   succeeded through BFF/CP and agent Core, journaling newer dispatch
   generations under the same `vm_id`:

   | Operation | Task | CP `expected_generation` | CP auto `desired_generation` | Core `legacy_generation` |
   |---|---|---|---|---|
   | ordinary attach | `AttachVolume-de10b12e909ba91a6fed40d1f0791678` | NULL (auto) | `1798499660571` | `1798499660571` |
   | ordinary detach | `DetachVolume-3610c3ab7edec871105243121bbb1d07` | NULL (auto) | `1798499662949` | `1798499662949` |

   VM desired-generation fence remained baseline `1798499595389` after both
   ordinary operations; vm-config disk order returned to baseline and sidecar
   media/boot_order stayed empty.
3. **Direct-kernel ISO attach after ordinary storage** accepted HTTP 200 and
   reached `Succeeded`:

   | Field | Value |
   |---|---|
   | task | `AttachIsoMedia-49120e73eedf776a8785b465c3d232bb` |
   | idempotency key | `request:qual-direct-iso-attach-1213` |
   | CP `expected_generation` fence | `1798499595389` (caller fence) |
   | CP auto `desired_generation` | `1798499665657` (newer than ordinary detach `1798499662949`) |
   | Core `legacy_generation` | `1798499665657` (matches CP auto dispatch) |

   No `STALE_GENERATION`; CP/Core operation rows all succeeded. Media desired
   row `Attached`; sidecar recorded `iso-direct-1213` with baseline
   `base_disk_order`; vm-config carried readonly `Raw` media disk at canonical
   path. Exact `operation_id` replay returned the same task, no new operation,
   and unchanged media row/sidecar/config. Reuse of the same `operation_id`
   with a different payload returned 409 `CONFLICT`; replay with a stale
   `expected_generation` returned 409 before journaling/mutation and preserved
   the single media row/sidecar/config. A stale fresh attach request also
   returned 409 `CONFLICT` before journaling/mutation.
4. Direct-kernel ISO start succeeded (`StartVm-f6412efc5924a39369d78c3628f18f43`,
   CH state `Running`) with the persisted readonly media disk; host ISO sha256
   remained `77aedfcb...`.
5. **Direct-kernel ISO detach after ordinary storage** accepted HTTP 200 and
   reached `Succeeded`: task `DetachIsoMedia-b6cf235c7bd0566a10aa57a9dcb9830f`,
   expected fence `1798499673243`, CP auto dispatch `1798499738067`, Core
   `legacy_generation` `1798499738067` (newer than attach). Media desired rows
   returned to 0, sidecar media empty with baseline disk order, vm-config no
   longer carried the ISO disk. Exact replay same task/no new operation;
   stale/mismatched replay 409 before journaling/mutation, VM desired
   generation still fenced at `1798499673243`.
6. **Permitted empty `UpdateBootOrder` after ordinary storage/media cycle**
   accepted HTTP 200 and reached `Succeeded`: task
   `UpdateBootOrder-2addb914d9924977954927fed9b0be58`, expected fence
   `1798499673243`, CP auto dispatch `1798499740943`, Core `legacy_generation`
   `1798499740943` (newer than detach); boot_order remained `[]`. Stale
   expected_generation refused 409 before journaling/mutation; non-empty boot
   order still refused 409 `BOOT_ORDER_REQUIRES_FIRMWARE`.
7. Direct VM delete (`ce7f3c5bdd8221ccb5834fdc25e5d958`) succeeded, removing
   sidecar and vm-config with no CH residue.

Direct fixed-defect evidence file
`direct-kernel/iso/generation-evidence.txt` sha256
`7e49777031028e5da7acfd10332ad9b3c76cc9f8b329a72d9b98ae0cd7a442ed`;
ordinary-storage evidence `direct-kernel/ordinary-storage/generation-evidence.txt`
sha256 `1290aaeb72d3df808a3bd230e2242126a82e4b4b8379b3bb99f69cbe10dff292`;
observation record `direct-kernel/iso/direct-kernel-observed.txt` sha256
`d4b7c2fcb75e3f2c390b2b65e730cc3b0246d88d81ea0b0e7047e22eae1ad070`.
No hidden workaround was applied; CP now separates the caller
`expected_generation` fence from the auto dispatch generation, while Core
preserves its legacy-generation fence (all newer than prior journaled ops).

Direct-kernel raw artifact hashes (under
`.../run-20261228T230028Z/direct-kernel/iso/`):

| Artifact | sha256 |
|---|---|
| `attach-plain.json` / `attach-replay-exact.json` | `d34d98b91bfb798cee75a1e8935091f2ee916e499b054b7220b9f49821fa9c7d` |
| `attach-task.json` / `attach-replay-task.json` | `bb4d9680e269ba8ddae1e1865addff39ac9e53f69ae8737bbc971cfbc990c7fd` |
| `attach-stale-generation.json` | `ee3e1fbb51bdcfdec4a5d11cb929bf0d0fdebdac9515d4eb0571deb12ce0d18e` |
| `attach-replay-stale-generation.json` | `ccbefd6c9347e8c506af63cd4cf160fd03ca987836783335738fbd18e0285b8f` |
| `attach-reuse-mismatch.json` | `2604ae5b4b5eccc2253697c5977d0c23f114c16515f11aaa4dae829f85b3851f` |
| `detach-plain.json` / `detach-replay-exact.json` | `29a7d6a2c6eef78c481e9c9b9c2856e2a410f6564ebbaedbfdae4e06d5d1ab7d` |
| `detach-task.json` | `d3713c92d2ee6cf469ce9da21c49ce4c2db23d7ffcfe4e08471a5f87fee79f35` |
| `detach-stale-generation.json` | `3ca61d63e09bcfaa1011de84b849d20734679d909084b50827cb041d21e78a1a` |
| `empty-boot-order-after-storage.json` | `54d014ae663128649b42c971c98cc28c129aee657fc6ed7b00ef96d9631f45cb` |
| `empty-boot-order-task-after-storage.json` | `a0eb3ea7f64f30365d9dbac02cea4350f82fb04f94dc2faaa24d47d880482a22` |
| `empty-boot-order-stale-generation.json` | `3eeb84a00b2a7b5df546758bc591db6b21640af70837e20283e43a56ca273eb6` |
| `boot-order-nonempty-refused.json` | `56cd8b293f04a7234673f60e653914ba7b5499ab67d5769eb1ad7ebf1371372a` |
| `start-iso-attached.json` | `e2e0aa4b30930667008f9615159d66224ab1fe657c5c6727531975fa39db2504` |
| `start-task.json` | `3bc670cbb4c938f99096516b07da07b8e1c128985b679cee1914fa88e5d874e1` |
| `ch-argv.txt` | `3a5dae23b5e583c2238f9b42842eebc57963c9a40600d8f81b58a401f71289ca` |
| `vm-info-running.json` | `5b9a875205c6c17d101cad887a77ea04ab8bb19a78d40a184eb26d85a8d8e4ca` |
| `delete-task.json` | `3b2827fd17fa03f20e00fe53086fe93bfa7cb84832ed9bee0db821ca3140bff6` |

Stale responses recorded `CONFLICT` with message pattern `stale generation for
vm <id>: expected <n>, current <m>` (attach stale expected `1798499595486`
current `1798499595389`; detach/empty-boot stale expected `1798499673340`
current `1798499673243`); replay with changed expected generation returned
`operation_id ... was journaled with expected_generation Some(...), not
Some(...); a replay must repeat the original observed generation`; payload
reuse mismatch returned `operation ... already exists with a different ISO
media/boot-order request`.

## Evidence IDs, state hashes, and audit counts (attempt 2)

Key IDs (`ids.txt` sha256
`b34f8360f976d104bdb1ffb28fccc21f971ac4e89d03e3913fb8561bac179422`):

```text
VM_ID=9b56aaf2ccb918d3ddbd5eb456d7b1cb
create_task=da65e23f68c34abd4798897f5ca64172
ISO_IMAGE_ID=cd85c10490b4f82da878442334c9a421
VOLUME_ID=758696100b3a5959e9d6d8fd653728dd
BASELINE_DISK_ORDER=758696100b3a5959e9d6d8fd653728dd
BASELINE_CONFIG_SHA=2284c435515d97253649091dea617c0bcd45630fc6c8b3aa64e3206a7e937b17
ATTACH_ID=iso-qual-1213
ATTACH_TASK=AttachIsoMedia-8403279c14a374b3b271adb149452c7d
BOOT_OP=qual-boot-order-1213
BOOT_TASK=UpdateBootOrder-36789e50c74f46ceb711abc64af7fc43
ORDER_MEDIA_FIRST=["iso-qual-1213","758696100b3a5959e9d6d8fd653728dd"]
DETACH_TASK=DetachIsoMedia-6eebf90a12b29ef3411444a157ad9495
DATA_VOL_ID=518745e15938d6c478722e61963b6032
DATA_VOL_TASK=f2e58081b1738ed222d950b8e3f57197
OTHER_VOL_ID=116c48ea79be7af31d2e6e87e12c9b89
OTHER_VOL_TASK=2c4fb8f19ed5f332a44cb6b54cfcd553
DIRECT_IMAGE_ID=7d84e5ff7855c26d13c6a06b53a4dfea
DIRECT_VM_ID=51f85979be1a4358e1e3a984ab2da8a0
DIRECT_VM_TASK=8247ec68b3bd9e3e39a98c4d3a950262
```

Sidecar/config state hashes:

| State | `vm-media-state.json` sha256 | `vm-config.json` sha256 |
|---|---|---|
| `baseline` (sidecar absent) | (absent) | `2284c435515d97253649091dea617c0bcd45630fc6c8b3aa64e3206a7e937b17` |
| `attached-stopped` / `attached-running` | `0b77feb51c6df5cdcd43744b748c3082b54822a8a27940818ab92561c544772f` | `770108020f2fb274afcb9b608e5747094b5e243a88822ddad8892725df2cc6ed` |
| `boot-order-set-stopped` | `6c513416ae03a633487e5f87b2af0dae7ce52016468e85a9a9c20c87a35a902e` | `a338768e69d9cabc0610b9dfd9fce78c9df83dbcb176634533252284876b3f19` |
| `detached-stopped` | `3c6ecf3e196c260ed78edcf85698dd8da6439b53200a91250971dafbf93e1156` | `2284c435515d97253649091dea617c0bcd45630fc6c8b3aa64e3206a7e937b17` |
| `ordinary-storage-attached-stopped` | `b050e39ddb3892e2567d00f228ce3667e092bfa56f633ae85be2465677de551a` | `61e5d9c76dccff117b30273b2bc20e964bd400658049505b13cd143d203b7c99` |
| `ordinary-storage-detached-stopped` | `3c6ecf3e196c260ed78edcf85698dd8da6439b53200a91250971dafbf93e1156` | `2284c435515d97253649091dea617c0bcd45630fc6c8b3aa64e3206a7e937b17` |
| `hybrid-attached-running` | `18c69aaf0151207c204c5d68d911c954470f712ffefbea78f4d99029903bd787` | `6041cb81b255547c20dbc46c21d157380e3e503a813a5c86972fb0f9fc753fe9` |
| `hardening-*` states | `04a9839c049e579dfc50fb791f57efed3969deaa5e97e5df26da5ef59cc31bf2` | `a3883aae15c403f6be9f3ee08158024a400db6bd3fb30c3ad0815ae0b9a12e9f` |
| `direct-kernel-iso-stopped` / `direct-kernel-iso-running` | `a0bfb398894ebb998eda95298e6f58e0f014e95e1efa62f8fa21ed10bae786bf` | `13babe7dc2d0837c110ba866b15c7228a37f65e80b5342c4ca9dcbd8d1e04ca1` |

Attempt 2 CP audit counts from `db/controlplane-queries.txt`:

```text
image.iso_media_register success=20 failed=15 denied=1
vm.iso_media_attach       success=25 failed=24 denied=2
vm.iso_media_detach       success=7  failed=9  denied=2
vm.update_boot_order      success=9  failed=20 denied=2
volume.create             success=3  failed=2
volume.mutate             success=4  failed=14 denied=2
vm.mutate                 success=40
```

Attempt 2 evidence DB/log hashes:

| Artifact | sha256 |
|---|---|
| `db/controlplane.db` | `b92a8fdbbaeb718c4584e826020631d2a02c6b37b1daf876d40485644b519d8b` |
| `db/core.db` | `46745eab53a7e635a0c07a4ad9642f01423867e3809aed28150762d968d1574d` |
| `db/stord.db` | `f28a6549f985fe15faaa78e67218d21595e44340dca3f0f89cf0244d3573f958` |
| `db/controlplane-queries.txt` | `b1aaa317717b940cadfc21e5a5a1d6b8408df12cb4b38531bbcd0ded565b914c` |
| `db/backing-stat-sha256.txt` | `3d8f73132c25e644a0a687ec6776d937c13f6a84d94a7f77f18553f63ab13692` |
| `logs/agent.log` | `911b2f1fd2527f96c67dffc8ef5d1b75fb0170961a31ebe473688d3d505c004d` |
| `logs/controlplane.log` | `7e63c30363b3fe7db9e408aef6e9ed73938dc80a3b963cd45051ddbfef658a38` |
| `logs/nwd.log` | `1d6583c22e97b0a083911ff6ab322da25e4c8dbdc53ec79881c5a4220cdf8d0c` |
| `logs/stord.log` | `c09428b57c45a46ac214c4b85d4c15f4d5dcc1858b724d78bf3981bb4ba55311` |
| `guest-evidence.txt` | `0095d7ae1e5001fbc0ca019cdd82cb46987ba17cca0196b499db5e5852a55794` |
| `duplicate-behavior.txt` | `adabebd0735b3cae348efe8e6e3510035624eb3b8bffdf7d9d003b711365fa06` |
| `negative-fixture-results.txt` | `5eda21815e00ae45f9e86a06f537b9fd47036c52d8d4eff32b5646955a1e931b` |
| `firmware-boot-order-observation.txt` | `9ebbe185cdfb418b6f5c47b8a01583e08e51cae0f2ced19366146956f5d809dd` |
| `gaps.txt` | `086a959e452391b74b37e1e4674622e0f0a5eebb2815294722afa1c161560003` |

## Per-leg results (attempt 2)

| Leg | Result | Evidence summary |
|---|---|---|
| Production-default gate (13 probes before injection) | **PASS** | Typed 501/400/409; zero state/sidecar/capability/operation/outbox diffs; audit 5→18 only 13 failed `volume.mutate` rows; media/boot and online-volume tokens unadvertised/default-off. |
| Capability inject/revert | **PASS** | Exactly two tokens added; post-revert exact base hash; 3 post-revert 501 refusals; no state/media changes; flag removed and injector stopped. |
| Registration/authz/validation/default-off matrix | **PASS** | Admin-only registration, non-owner 403, malformed/unsafe/duplicate/oversized/missing fields refused before journaling, default-off 501 refusals with only 31 failed/denied audit rows and intact state; VM detail gates verified firmware/direct. |
| ISO9660 plain media attach/detach + guest scan | **PASS** | `AttachIsoMedia-8403...` / `DetachIsoMedia-6eeb...`; readonly raw virtio block disk `vdc`, `sig=CD001 udf=none`, marker present, root record fields; detached boot absent; config/sidecar baseline restored. |
| Hybrid ISO+UDF registration/attach/guest scan | **PASS** | `install-udf.iso` registered/attached; guest reports `sig=CD001 udf=NSR02`, marker, RO/non-removable block disk; admin detach and cleanup restored baseline. |
| Negative fixtures | **PASS** (17 invalid) | 17 malformed/bad/truncated/path-escape fixtures all failed closed `ISO_MEDIA_INVALID` with no persisted media row/disk/sidecar; `unreadable.iso` root-DAC warning only. |
| Duplicate/collision/idempotency/stale/running/capacity/refusal matrix | **PASS** | Same-config duplicate accepted with separate auto generation (`AttachIsoMedia-706196...`, Succeeded); different-config duplicate 409; exact replay same task/single side effect; stale 409; running/storage-detach-referenced/unknown/unsafe refusals; no unexpected journal rows; boot-order referenced detach refusal. |
| Boot-order persistence/respawn/clear | **PASS** | `UpdateBootOrder-36789...` persisted media-first in CP/sidecar/vm-config; guest saw ISO first; clear empty restored baseline; repeated start/respawn with media-first verified. Firmware behavior itself not proven (see gaps). |
| Ordinary storage coordination | **PASS** | Ordinary data volume create/attach/detach on sidecar-bearing VM succeeded; ordinary disk preserved; ISO media rows/sidecar/boot_order coordinated; storage detach refused while referenced by boot order; baseline restored. |
| Direct-kernel critical regression | **PASS** | Ordinary attach/detach auto generations followed by direct ISO attach/detach and empty boot-order with newer auto dispatch generations, separate expected fence, replay/stale/mismatch fencing, start/CH Running, non-empty boot-order 409, cleanup. |
| Hardening tamper probes (alive/dead VMM) | **PASS** (targeted) | Alive-VMM and dead-VMM probes for swapped paths, symlinked parent/sidecar, replaced fixture, malformed sidecar, duplicate/unknown/wrong boot-order, wrong disk order all failed closed (`ISO_MEDIA_INVALID` or `INVALID_REQUEST`) with no CH residue; files/fixtures restored byte-for-byte. |
| Sidecar lifecycle/delete cleanup | **PASS** | Empty boot-order/clear/detach/delete lifecycle; VM delete removes sidecar/config; no scoped CH residue; firmware and direct VMs clean. |
| Final probes, teardown, host comparison | **PASS** | No lab CHV/cap-injector process, no new nwd journal/link/netns/nft/dnsmasq, test dir removed, no flag/`__pycache__`; host diff only timestamp and pre-existing host CHV DB/monitoring activity. |

## Gaps, explicit non-claims, and follow-up

1. **#1213 evidence now passes Wave 8d requalification**, and the previous
   cross-resource `STALE_GENERATION` defect is fixed on live direct-kernel
   attach/detach/empty boot-order after ordinary storage operations. Issue
   #1213 is still left open for the owner's final review/closure; this evidence
   branch does not close it.
2. **Firmware boot-order behavioral proof is not claimed.** The non-bootable
   marker ISO and serial console prove media presence/read, persisted
   ordering, disk reordering, and refusal/replay behavior, not that firmware
   honored the boot-order hint before falling through to the OS disk.
   `firmware-boot-order-observation.txt` records this gap explicitly.
3. **Root-DAC unreadability is not enforceable in this root-run environment.**
   `unreadable.iso` (mode 000) attached successfully via root privilege; this
   is an environment limitation, not evidence DAC-unreadable media would be
   accepted by a non-root runtime.
4. **Explicit online volume attachment-id enablement and durable attach
   correlation resolution are unit-only.** Production-default binaries refuse
   `online=true` with typed 501 `FEATURE_UNAVAILABLE` before journaling; no
   live config/env enablement hook was injected. Ordinary offline storage
   attach/detach is live-covered.
5. **Create-time boot-order/media parity and sidecar `Ambiguous`/inspect-required
   ambiguity are unit-only.** Clearing boot order restored the captured
   create-time baseline live; create-time sidecar failure injection and
   request parity are not claimed live.
6. **Direct-kernel lower-level runtime `UpdateBootOrder` refusal** is not
   HTTP-reachable because BFF refuses non-empty boot order with 409
   `BOOT_ORDER_REQUIRES_FIRMWARE`; Core/runtime persisted-process
   `BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED` remains unit/runtime-test-only.
7. **Tamper/fail-closed coverage is targeted, not exhaustive.** Alive/dead
   VMM probes covered the enumerated tamper cases and restored files
   byte-for-byte; this is not a claim that every hostile filesystem state is
   enumerated.
8. **No production token enablement, advertisement, UI/browser qualification,
   ATAPI/CD-ROM/eject behavior, cloud-init editing, or O4 claim.** Media is a
   read-only raw virtio block disk; qualification uses chvctl, BFF HTTP, CP,
   agent/Core runtime, guest scan, DB/audit rows, and persisted files.
9. **Qualification-only harness adaptations** (deploy `media_roots`, private
   mount/net wrapper, DB-only two-token injector, staged fixtures) were used
   only in the isolated lab and are disclosed above; none is committed to
   this evidence branch.

## Teardown and host comparison

- Attempt 2 teardown passed no-cloud-hypervisor-process, no-new-nwd-journal,
  no-new-host-link, no-new-CHV-network-namespace, no-new-nft-table, and
  no-nwd-dnsmasq checks; test dir removed cleanly.
- No scoped lab CHV/cap-injector processes, no capability flag
  (`/tmp/opencode/qual-1213-wave8d-cap-enabled` absent), no harness
  `__pycache__`, and no scoped `/tmp/opencode/qual-1213-wave8d` mountinfo
  residue. `/tmp/opencode/qual-1213-wave8d-root/deployments` contains only the
  preserved attempt 1 failed directory under the isolated root; host
  `/var/lib/chv-qual/deployments` contains only pre-existing entries.
- Host guard snapshots: before
  `/tmp/opencode/qual-1213-wave8d-host-before.txt` sha256
  `f3c0c305d954623a93e8a2e338d9f5abed9ca4d0288215d820cead0caf20d9a5`
  (captured `2026-12-28T22:36:37Z`); after
  `/tmp/opencode/qual-1213-wave8d-host-after.txt` sha256
  `f2e8525a4f268a23d39874a3811b69dbe4784bba2b8fffb19e56456619759367`
  (captured `2026-12-28T23:16:07Z`); diff
  `/tmp/opencode/qual-1213-wave8d-host-after.diff` sha256
  `053d8fe123cd7bd4fab4954aaacc7ef135ef6c7f8627bfcd4218a3a9fd2319d6`;
  guard script `/tmp/opencode/qual-1213-wave8d-host-guard.sh` sha256
  `56d5e06fa280096529c9561a16e4460ae007a2ff79cf6059a29985c1ddb8000b`.
  Diff shows only the captured timestamp and pre-existing host-service-driven
  CHV controlplane/monitoring DB/WAL/SHM activity; host CHV systemd PIDs
  `3566934`/`3566943`/`3566941`/`3567059` and start times unchanged, no new
  host Cloud Hypervisor processes, and no new lab namespace/link/nft/mount
  entries.
- Pre-existing unrelated host residue (host systemd CHV services, prior
  `/tmp/opencode/lab` Cloud Hypervisor process, and leaked `/tmp/.tmp*` python
  fake-CH processes from other worktrees) was left untouched and is not
  attributed to this run. Candidate worktree remains clean after the run.

# Wave 9 addendum: firmware boot-order behavior, non-root DAC refusal, UI/browser smoke, and enablement checkpoint

**Date:** 2026-12-29
**Issue:** #1213 (ISO/CD-ROM media attachment and firmware boot-order ordering)
**Candidate:** `c819c42abc4b8540836c55c38687f790b14b3f3c` (branch
`evidence/1213-firmware-boot-order-qual`, worktree
`/tmp/opencode/chv-wave9-1213-fw-qual`, based on `origin/main`)

## Status and outcome

**Focused Wave 9 qualification passed with explicit limitations. Issue #1213
remains open and is not closed by this evidence run.** The isolated,
production-shape non-root deployment passed (200 PASS / 0 FAIL / 0 WARN;
scenario `rc=0`, finished `2026-12-29T13:44:24Z`) and covered:

- production-default refusal and default-off UI/API gates for
  `iso-media-attach` and `boot-order-ordering`;
- capability-injected live attach, persisted boot-order set/reverse/clear,
  start/stop, detach, and read-only raw block-disk config generation;
- non-root DAC refusal for mode-000 and wrong-owner ISO fixtures;
- a real Chromium login and Hardware-tab browser smoke for both default-off
  and enabled UI states.

**Observed boot selection: both `media-first` and `volume-first` boots started
`Boot0007 "Ubuntu"` via `shimx64.efi` and ran the Ubuntu cloud-init guest scan;
neither console contained the ISO GRUB payload marker. The product emitted the
requested disk order correctly in persisted `vm-config.json` and live CH disk
order, but the ISO fixture was not selected in either order.**

**However, the ISO fixture failed partition-table validation and was never
independently proven bootable; no firmware boot-manager enumeration or
standalone fixture boot is archived.** `xorriso` reports a GPT entry-array
overlap and `sgdisk` reports invalid/overlapping MBR partitions and
main-table/first-partition overlap; all three archived serials show only Ubuntu
`Boot0007`, never an ISO ESP/`ISOHybrid1`/`BOOTX64.EFI` entry. This run
therefore proves only that the fixture was not selected and Ubuntu booted in
both orders. It does **not** establish whether pinned firmware ignores valid
disk ordering or whether the fixture itself was simply unbootable;
firmware-order discrimination remains unproven. `boot-order-ordering` has no
positive ordering evidence and **must not be marked supported or enabled** on
this run; both tokens remain default-off/unadvertised in production. No
production token was enabled or advertised by this run.

Two failed qualification attempts preceded the passing attempt, both from
harness/serving-layer issues rather than #1213 mutations:

1. Direct control-plane browser load failed because the pre-existing
   control-plane CSP (`script-src 'self'`) blocked the static SvelteKit build's
   inline bootstrap script. The UI smoke was then run through the repository's
   loopback screenshot edge proxy with the blocker recorded separately.
2. The strict browser failed-request check treated normal `net::ERR_ABORTED`
   SSE/poll aborts during navigation/teardown as failures; the harness now
   records these separately in `aborted_requests` while still failing on
   non-abort failures.

Neither failed attempt nor the passing attempt patched production code,
`/etc/chv`, or `/var/lib/chv`.

## Candidate build, environment, and provenance

- Candidate worktree `/tmp/opencode/chv-wave9-1213-fw-qual` remained clean at
  `c819c42abc4b8540836c55c38687f790b14b3f3c`.
- Release binaries and the SvelteKit UI were built from detached build
  worktree `/tmp/opencode/qual-1213-wave9-build` into target dir
  `/tmp/opencode/qual-1213-wave9-target` and staged under
  `/tmp/opencode/qual-1213-wave9-root/`.
- Build log `/tmp/opencode/qual-1213-wave9-build.log` sha256
  `c59bd1abf0237f00e5d6928ffbf18f710db1190410ac737693ce729fa1e7bd57`
  (`BUILD_RC=0` in `/tmp/opencode/qual-1213-wave9-build.rc`); UI build log
  `/tmp/opencode/qual-1213-wave9-ui-build.log` sha256
  `ac03d3cde9e99180b5dc081b491991f225be225cf9eb26a85dd833a6ed397077`;
  staged root manifest `/tmp/opencode/qual-1213-wave9-root-stage.txt` sha256
  `a7defd17bb06e374978413ad3418f25d685e38ba6034fd669428a024de78545a`.
- Host: `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2
  12:32:28 UTC 2026 x86_64`; `/usr/bin/cloud-hypervisor` is Cloud Hypervisor
  `v53.0`, Migration Protocol Versions `0`.
- Staged `CANDIDATE_SHA` sha256
  `9b0e603b2ee4ae07eaaac27542148d9aa9541efe14d17d79b2079be12648f153`,
  content `c819c42abc4b8540836c55c38687f790b14b3f3c`.

Staged binary hashes (`/tmp/opencode/qual-1213-wave9-bin-hashes.txt` sha256
`095a0f03fad4563f0b2a1177b3fd84e8817576d245e171d98d68258bd8becf2c`):

| Artifact | sha256 |
|---|---|
| `bin/chv-agent` | `f69aece44b1a1af5b1fb473efe7ee5ab82c1eef85e65988374f631ea737b8011` |
| `bin/chv-controlplane` | `71e48498306107d621efc36d72f4304be954bd6546b64aecad6e720eb357bfb8` |
| `bin/chv-nwd` | `04de82cca5e50c56d6e082636a250dc73ada58cfbd8373801892077273d44a09` |
| `bin/chv-stord` | `2d50164d84afab2fa752eaa3fdb3673cf15d16d0711991b593355b0af6236bd4` |
| `bin/chvctl` | `e3c5d7b29fe73b70403bbea947e5b819dce028e2377685cca025b6e96df1d417` |

Pinned/staged fixture hashes (`/tmp/opencode/qual-1213-wave9-fixture-hashes.txt`
sha256 `87492b2ca479d96ff6c9c1ed2fdc53e048050fd9ba5abcb326da46ba4138114d`):

| Artifact | sha256 |
|---|---|
| `hypervisor-fw` (4,194,304 bytes) | `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| `images/noble-server-cloudimg-amd64.img` | `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9` |
| `media-1213/bootable.iso` (17,825,792 bytes) | `64492dcda9dab7e89d5ff7160f8854034e390bd4309abc2821f900e003070b56` |
| `media-1213/bootable-b.iso` | `646eaf305841f819715ecdf1e9003f9d47ced9afa83977ce25e5abb2a28964ab` |
| `media-1213/bootable-csv.iso` | `bb4137069311436f0e972385fb05d985b598f8865a8f519d7fea8f81b745d6f8` |
| `media-1213/install.iso` | `77aedfcb8dc8a0b47b1ac5601bbdcec371fa2db5ba4c284686a37ef1f316c17d` |
| `media-1213/unreadable.iso` (mode 000 root:root) | `77aedfcb8dc8a0b47b1ac5601bbdcec371fa2db5ba4c284686a37ef1f316c17d` |
| `media-1213/wrong-owner.iso` (mode 600 nobody:nogroup) | `77aedfcb8dc8a0b47b1ac5601bbdcec371fa2db5ba4c284686a37ef1f316c17d` |
| `media-1213/install-udf.iso` | `1bd56ca962e1038848e4f4b1a9f5aa4700f56efdbb52bf68878b8ce57ed3b2c9` |
| `media-1213/not-iso.bin` | `1da1303b1074be2e54057ec9a050e4f4f7d902a19bde1519f9eb23e33f16fc2d` |
| `media-1213/small.iso` | `359daae12bca832c30acd621d5104f7e556b7a41f1e81ad6c75644df2567744e` |
| `media-1213/truncated.iso` | `6238f2907a80d8ab46f3f0c8cc2ec98dc1c3d0833e4fb3b3ddb6a785bb5da682` |
| `media-1213/root-id-zero.iso` | `7a358a8f012b84420e798960fa5cb6b0092dd05a2179bd6b21d4632fa4871e40` |

The fixture `media-1213/bootable.iso` is an ISO9660/El Torito image with an
appended EFI image (`/efi.img`) and GRUB configuration that emits
`CHV-WAVE9-ISO-PAYLOAD-BOOTED-1213` (the `-B` variant in `bootable-b.iso`
emits `...-BOOTED-1213-B`). **Its hybrid GPT/MBR layout failed offline
validation** (post-run read-only inspection recorded at
`/tmp/opencode/qual-1213-wave9-review/fixture-validation.txt` sha256
`4f3794db6be8d32b83634974905967fbbe2334c9689fa85432bce4eab23ed528`):
`xorriso` reports `GPT entry array : 2 248 overlapping` with GPT partitions
`ISOHybrid` (start `0`) and `ISOHybrid1` (start `136`), MBR type `0xef`
partition at `136`, and `sgdisk -p`/`-v` report `Invalid partition data!`,
`Problem: MBR partitions 1 and 2 overlap!`, and `Warning! Main partition table
overlaps the first partition by 64 blocks!`. No standalone fixture-boot test or
firmware boot-manager enumeration is archived; archived serials show only
`Boot0007 "Ubuntu"` and no fixture ESP/`ISOHybrid1`/`BOOTX64.EFI` entry, so
firmware ESP recognition is not claimed.

Marker/scan offsets: the GRUB payload marker
`CHV-WAVE9-ISO-PAYLOAD-BOOTED-1213` is at offset `6217921` (`0x5ee0c1`), and
the ISO `/marker.txt` payload `CHV-WAVE9-ISO-PAYLOAD-MARKER-1213-PRESENT` is at
offset `16846848` (`0x1011000`); both are beyond the 4 MiB scan window.
Separately, the archived Ubuntu cloud-init scan searches for
`CHV-ISO-MARKER-1213-PRESENT` (built in `user-data.yaml` line 15 from
`CHV-ISO-MARKER-1213-` + `PRESENT`), not the Wave 9 payload marker, so
`found=0` would occur even if the Wave 9 marker were within the scan window.
The serial-line GRUB marker absence and fresh Ubuntu boot IDs remain valid
evidence that the Ubuntu guest path ran, but prove only that the ISO payload
did not execute—not that a valid fixture was rejected due to boot ordering.

## Qualification-only harness adaptations (disclosed)

All harness files live outside the repository under
`/tmp/opencode/qual-1213-wave9*`; no candidate source was modified.

- **Isolation:** `unshare -m -n -p --fork --mount-proc` with private mounts,
  loopback brought up inside the private net namespace, and disposable binds
  over `/run`, `/var/lib/chv`, `/etc/chv`, plus `/var/lib/chv-qual` staged root.
  The host `/etc/chv`, `/var/lib/chv`, `/run`, host services, and pre-existing
  lab VMs were not modified.
- **Production-shape non-root runtime:** all four daemons ran as real `chv`
  uid/gid `997/988` with supplementary groups `987` (`chv-stord`), `988`, and
  `993` (`kvm`) using `setpriv`. Control-plane ambient/permitted caps were
  `0x400` (`CAP_NET_BIND_SERVICE`); nwd was `0x203400` (`CAP_NET_ADMIN`,
  `CAP_NET_RAW`, `CAP_SYS_ADMIN`, `CAP_NET_BIND_SERVICE`); stord and agent had
  no effective/permitted caps; agent `UMask=0002`, others `0022`;
  `CHV_ALLOW_INSECURE` was unset. Configs used production paths under
  `/etc/chv/*`, `/run/chv/*`, and `/var/lib/chv/*`; generated cert/secret
  ownership/modes match the production contract recorded in
  `logs/deployment-modes.txt`. This approximates the production systemd
  contract with `setpriv`; systemd cgroup/seccomp/`NoNewPrivs` sandboxing is
  not replicated (`NoNewPrivs: 0` in service identity).
- **Deployment metadata:** isolated metadata root
  `/tmp/opencode/qual-1213-wave9-deployments` is `root:root 0755` so `chv` can
  traverse; the test dir is `root:root 0700`.
- **Capability injection:** DB-only SQLite injector against the isolated
  control-plane DB adds exactly `iso-media-attach` and `boot-order-ordering`
  (preserving base tokens). The control flag
  `/tmp/opencode/qual-1213-wave9-cap-enabled` was removed and the injector
  stopped before freeze. Because the final snapshot intentionally captures the
  enabled leg, the archived isolated DB capability row still shows the two
  injected tokens; no production DB/token was touched.
- **UI edge proxy:** `scripts/screenshots/proxy.mjs` was copied unmodified to
  `/tmp/opencode/qual-1213-wave9/proxy.mjs` (sha256
  `9eb4db75652e6132f1eac165819db0df4e64f49f9ac9e468d5367714f0835b14`) and run
  on loopback `127.0.0.1:18081` forwarding API `8080` and agent `8444`. It
  strips CSP and routes `/ws/vms/...` to the agent, matching its documented
  repository screenshot/serving-edge behavior. This was required only because
  the direct control-plane CSP blocker described below is pre-existing; no
  production proxy/router/nginx code was changed.
- **Browser abort classification:** `ui-smoke.mjs` records `net::ERR_ABORTED`
  requests separately as navigation/teardown noise while still failing on any
  other failed request, page error, or console error.

Harness hashes:

| Script | sha256 |
|---|---|
| `scenario9.sh` | `d35ab5ee2869ae3c9bdf9cd33106d0718e0992d0cf2d7d03596bc8d5e2a8cde9` |
| `deploy9.sh` | `8c73b677d7740dff9569450295a68281182b4dc30441ec5a29aab94076220d8f` |
| `launch9.sh` | `c6559cac8b1e3ad1250b71d7ebbf11315f5dba7605f337b7c22513f7d81a4c59` |
| `ui-smoke.mjs` | `47c4111daf1ae7c6786a210a1b583c8eb49b0ea6810dcc68c6f81d2280526b8a` |
| `proxy.mjs` | `9eb4db75652e6132f1eac165819db0df4e64f49f9ac9e468d5367714f0835b14` |
| `lib.sh` (identical to candidate/Wave 8d) | `941a2729a09a835d031a814b0cb91ce7c138ec949b0ef9f069befec44ecb68d7` |
| `helpers.py` | `9f0e1be075e017d5068e220103a8b378dfb235ccfa501e86ea32e654d6ff873b` |
| `cap_injector.py` | `c4050a473410731bece1385d199d919b69cadd6f41353562891bfffb9e0fe091` |
| `host-guard.sh` | `56d5e06fa280096529c9561a16e4460ae007a2ff79cf6059a29985c1ddb8000b` |

## Executed command and archives

Passing invocation:

```text
unshare -m -n -p --fork --mount-proc -- \
  /tmp/opencode/qual-1213-wave9/launch9.sh \
  /tmp/opencode/qual-1213-wave9/deploy9.sh \
  --exec /tmp/opencode/qual-1213-wave9/scenario9.sh \
  > /tmp/opencode/qual-1213-wave9-run.log 2>&1
```

- Run log `/tmp/opencode/qual-1213-wave9-run.log` sha256
  `8a034da05c3dfa8950d70599b8df697d2f8c1bd783ecba1de00ad5a1c3e54350`
  (`200 PASS`, `0 FAIL`, `0 WARN`; deploy9 + scenario `rc=0`).
- Passing evidence archive:
  `/tmp/opencode/qual-1213-wave9-evidence/run-20261229T134116Z/`
  (244 files, 4.2 MiB; `latest` symlink points here). `result.txt` sha256
  `5d0c845f73091cd067f86e07b9ffdcf3955c2fd8844a84375e9004874b365a98`
  (`scenario_rc=0`, `qual_errors=0`, `qual_warnings=0`, finished
  `2026-12-29T13:44:24Z`); `summary.txt` sha256
  `e695bf0e7c452c285f44fbd2c37fc1908b858d08424090acc0e21800b0ff0a75`.
- Preserved checksum manifest for all `/tmp/opencode/qual-1213-wave9*`
  archives/top-level artifacts:
  `/tmp/opencode/qual-1213-wave9-evidence/SHA256SUMS` sha256
  `eb7d7258a341c87620a2227ce6148c62b5b440f2cc63e11098baccafcf036fb8`
  (470 file hashes).
- Failed attempt 1 evidence:
  `/tmp/opencode/qual-1213-wave9-evidence/run-20261229T133534Z/`
  (84 files, 2.7 MiB), `result.txt` sha256
  `82f7c45d831dc675ae233db71d1117428f7d4ec7caf9b0e801ba744d9961781c`
  (`scenario_rc=1`, `qual_errors=2`); direct-CP CSP browser failure JSON
  `ui/ui-smoke-off.json` sha256
  `89a4fd90373939612440a275b72fe954a5ed3290052341120eb57f597719a06c`
  contains `Executing inline script violates ... 'script-src 'self'' ...`.
  Preserved deployment copy:
  `/tmp/opencode/qual-1213-wave9-calibration/calibration-run-csp-failure/`.
- Failed attempt 2 evidence:
  `/tmp/opencode/qual-1213-wave9-evidence/run-20261229T133933Z/`
  (89 files, 3.0 MiB), `result.txt` sha256
  `7d07533440e59367b194acd8f6ce552bd934093b8cc7de231e80cfbaa915a119`
  (`scenario_rc=1`, `qual_errors=2`); `ui/ui-smoke-off.json` sha256
  `eaf6c0cffdfa13ed28f520ff0fdcdfa83a285f336000784779dc8c053842bdc9`
  shows the intentional failure on `net::ERR_ABORTED` SSE/poll requests.
  Preserved deployment copy:
  `/tmp/opencode/qual-1213-wave9-calibration/calibration-run-ui-abort-only/`.
- Earlier calibration deployment logs/map are preserved under
  `/tmp/opencode/qual-1213-wave9-calibration/` (32 files, 176 KiB).
  Successful deployment logs and `deployment.map` were verified byte-identical
  to archived evidence copies and the deployment test dir was removed.

## Production-shape non-root deployment result (PASS)

- Isolated `/etc/chv` and `/run/chv`/`/var/lib/chv` state were generated with
  the documented production ownership/modes (`/etc/chv` `0755 root:root`,
  certs `0750 root:chv`, configs `0640 root:chv` except `stord.toml`
  `root:chv-stord`, `encryption.key` `0600 chv:chv`, `bootstrap.token`
  `0640 root:chv`, `encryption.env` `0600 root:root`; `/var/lib/chv`
  `0755 chv:chv`; agent/cache and nwd metadata `0700 chv:chv`; storage
  `0770 chv:chv-stord`).
- Control-plane first-pass migrations and second-pass startup ran as `chv`
  using a dedicated `/etc/chv/encryption.key`; admin `qual-admin`
  (`username=admin`) and one-time bootstrap token were seeded into the
  chv-owned DB; token was consumed after enrollment; `chvctl` login, network
  `default` (`10.200.0.0/24`), image `ubuntu-noble`, node `qual-node-1`
  `TenantReady`/healthy all passed.
- Service identity (`logs/service-identity.txt` sha256
  `14fa36b67d13445ffb0a3abebc8d6f7734542ed70e99671b08cae2869132ada4`;
  `logs/deployment-modes.txt` sha256
  `20f26ee144241179fd035bc4f90a5dbc4eb10559b72111a3c729f6e8e1d489c6`)
  confirms all four daemons ran as non-root `chv` `997/988`; proxy/mount
  isolation held. `CHV_ALLOW_INSECURE` was not set.

## Default-off gate and capability injection (PASS)

- Base capabilities before enable (`capabilities-base-before-enable.json`):
  `["live-migration","live-migration.shared-storage","live-migration.memory-stream-tls","hugepage-accounting"]`.
- Before enable, VM detail omitted `summary.media_boot_gate`,
  `summary.media_attachments`, and `summary.boot_order`; attach and boot-order
  requests returned HTTP `501` `FEATURE_UNAVAILABLE`; no operation journal row,
  media row, media sidecar, or vm-config change was left behind.
- After isolated DB-only injection, capabilities were the four base tokens plus
  exactly `iso-media-attach` and `boot-order-ordering`
  (`capabilities-enabled.json`). Enabled VM detail gates reported
  `iso_media_attach_capability=true`,
  `boot_order_ordering_capability=true`, `stopped=true`, `boot_mode=firmware`,
  `firmware_boot=true`, `iso_media_attach_supported=true`,
  `boot_order_supported=true`.
- No production token advertisement or enablement occurred; the injector flag
  was removed and the injector process was absent before freeze.

## UI/browser smoke and pre-existing CSP serving defect (PASS via disclosed proxy, direct CP blocked)

- Direct control-plane login page (`GET http://127.0.0.1:8080/login`) returned
  the SvelteKit HTML with header
  `content-security-policy: default-src 'self'; script-src 'self'; style-src
  'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self';
  frame-ancestors 'none'` (`ui/direct-controlplane-headers.txt` sha256
  `8e706f9b20701332120f16c2d2b696ae149f4b68d23d9fe3be5579b627866811`;
  `ui/serving-edge.txt` sha256
  `21d21b8964a78ac24413c9d8d76d9f3d5ef7b938c7cc9b0ccf678d1343ad47ca`).
  Because `crates/chv-controlplane-service/src/api/router.rs` applies this CSP
  to served UI assets, Chromium blocks the build's inline bootstrap script and
  the login form never renders. Attempt 1 captured the exact blocked-script
  console error and failure screenshot.
- This is a **pre-existing serving-layer browser defect outside the #1213
  candidate changes**; it was not patched. The repository's documented
  screenshot edge proxy (`scripts/screenshots/proxy.mjs`, whose comment notes
  this same CP CSP/inline bootstrap issue and that it mirrors production nginx
  edge behavior) was used only on isolated loopback to complete browser
  qualification of the built UI and real BFF. Direct CP and fresh
  `install.sh` nginx/binary serving were not browser-qualified.
- Through `http://127.0.0.1:18081`, Chromium completed real login
  (`chv_session` `HttpOnly`, `Secure`, `SameSite=Strict`; `chv_logged_in=1`)
  and loaded the VM Hardware tab. Default-off smoke passed 18 checks
  (`ui/ui-smoke-off.json` sha256
  `f8bd6daf7bf7c609d3deaf3ca628cf8ff452651f8abdb575726fa375a1b0f1f9`,
  screenshot sha256 `25675e5b638525518749789ef2a9a69dd661e15f9a10b3d2a84460244bd6d9e4`,
  1440×1000): exact title `ISO media (read-only disk)`, label `Next boot,
  firmware-dependent`, truthful read-only/raw-disk and no-live-presence/no-boot
  wording, no ATAPI/CD-ROM/eject/cloud-init claims, both controls
  `aria-disabled=true`, capability-not-advertised reasons shown, and clicking
  each control opened no dialog.
- Enabled smoke passed 20 checks (`ui/ui-smoke-on.json` sha256
  `6041e1581dbbf5de6242c966736954e523fd2fc02b3e9163d8104cbea1c80148`,
  screenshot sha256 `316f824fcd2a7cb0c181f8fc4bf83a383d9943a178caf52d4edd99efea25041f`,
  1440×1000): attached read-only media row shown, detach blocked while the
  attachment is referenced by boot order, persisted media-first boot-order list
  rendered, attach dialog read-only/no-live-boot note validated, boot-order
  dialog note and media-before-volume selection validated, no ATAPI/CD-ROM/
  eject/cloud-init claims, and `0` console errors, page errors, or non-abort
  failed requests (navigation/teardown `net::ERR_ABORTED` requests recorded
  separately). The UI smoke is read-only: it does not mutate VM state; all
  mutations were exercised through API tasks.

## Firmware boot selection observation (order discrimination unproven)

Live product-flow evidence (`firmware-boot-order-observation.txt` sha256
`f83c697b9fa31f34244e35b7b8cceda0b740c78d8354e928e9d22533f330713a`);
VM `46edefdfe6cf14ae58835fadcbab9dc2`, boot volume
`d38b5af024f011fa953732c19d079892`, attachment `iso-qual-1213`,
read-only raw media source `/var/lib/chv-qual/media-1213/bootable.iso`:

| Boot leg | Persisted `vm-config.json` disk-id order | Live CH `vm.info` disk order | Serial boot selection | Guest scan `boot_id` | ISO GRUB marker |
|---|---|---|---|---|---|
| baseline | `d38b5af...` | `d38b5af...,_disk0` | `Boot0007 "Ubuntu"` via `HD(15,GPT,...)/EFI/ubuntu/shimx64.efi` | `a33ab61a-12ee-45b2-b1e0-5d733cc74c71` | absent |
| media-first | `iso-qual-1213,d38b5af...` | `iso-qual-1213,d38b5af...,_disk0` | `Boot0007 "Ubuntu"` via `HD(15,GPT,...)/EFI/ubuntu/shimx64.efi` | `ed30a645-e220-4301-bee7-f33c40314c64` | absent |
| volume-first | `d38b5af...,iso-qual-1213` | `d38b5af...,iso-qual-1213,_disk0` | `Boot0007 "Ubuntu"` via `HD(15,GPT,...)/EFI/ubuntu/shimx64.efi` | `d005aa98-1048-4c59-93d2-468dd1a4d1af` | absent |

Both media-first and volume-first boots produced fresh Ubuntu scans
`CHV-ISO-QUAL ... phase=scan` and `CHV-ISO-SCAN-DONE ... found=0`; neither
serial console contained `CHV-WAVE9-ISO-PAYLOAD-BOOTED-1213`. The attached ISO
disk appeared read-only `Raw` in persisted config and the product/CH live disk
order matched the requested boot order, but the archived serial lines show only
Ubuntu `Boot0007` selected in every leg and no fixture boot-manager entry.
Because the fixture failed partition validation and has no independent boot
proof, the ISO's non-selection cannot be attributed to firmware ignoring valid
boot order; firmware-order discrimination remains unproven. Host fixture ISO
sha256 stayed
`64492dcda9dab7e89d5ff7160f8854034e390bd4309abc2821f900e003070b56` across both
running boots.

Raw serial/console evidence:

- baseline: `boot/baseline/serial-key-lines.txt` sha256
  `aa95f6e27d007fb81d3ea31cfbd87f356a12d6e49383c95795c3aa4df504618e`
- media-first: `boot/media-first-boot/serial-key-lines.txt` sha256
  `f82adee2b57e4545965ac727c3a7beb530273fca6fb1217636683247316cb032`;
  `boot/media-first-boot/console.log` sha256
  `380bb4ecccffa0fb55fef0c729f9ce921af35da7202342fc4257a8bce22d5603`
- volume-first: `boot/volume-first-boot/serial-key-lines.txt` sha256
  `2dc942f8ca83035cff9f4e85144668735a5abe5eaa3d5b0718d98e848049ef28`;
  `boot/volume-first-boot/console.log` sha256
  `b6098394089f49a4b7f476e769c89cddce5f05c4ed4ccd55837ae6ed96cb09be`

## Boot-order persistence/clear and detach flow (PASS at product/config layer)

- `UpdateBootOrder-99c7b0d0fcaae97620c2c5988bc7b786` (media-first) and
  `UpdateBootOrder-706de2658381a737e454d766fbb9ff50` (reversed volume-first)
  both reached `Succeeded`; CP `boot_order_json`, media sidecar `boot_order`,
  `vm-config.json` disk order, and live CH `vm.info` disk order all matched the
  requested order (see table above). Task responses carried
  `semantics=next-boot configuration only; not live device presence or boot
  success` and `firmware_dependent=true`.
- `UpdateBootOrder-cd55c9bcdfd71d6e812aee9001851496` cleared order to `[]`;
  VM detail dropped `boot_order` while media stayed attached;
  `DetachIsoMedia-fa5d2f188cd990f3b5617f5d5232fd00` then reached `Succeeded`,
  CP media row returned to `0`, vm-config/sidecar returned to baseline disk
  order (`d38b5af...`), and host ISO sha256 stayed unchanged.
- Final state: VM desired power state `Stopped`, media rows `0`, boot order
  cleared `[]`, no scoped Cloud Hypervisor process residue.

## Non-root DAC refusal (PASS; resolves Wave 8d root-DAC gap)

With the agent running as non-root `chv` (uid 997), both negative fixtures were
registered (`HTTP 200`; registration does not read the source file), accepted
asynchronously, and then failed at runtime validation:

| Fixture | Mode/owner | Register | Attach HTTP | Task status / code | Agent error | State after failure |
|---|---|---|---|---|---|---|
| `unreadable.iso` | `0 0:0` | 200 | 200 | `AttachIsoMedia-67830f917137515217819f32ca90fea3` / `Failed` `ISO_MEDIA_INVALID` | `media.source_path — ISO media file is not readable read-only: Permission denied (os error 13)` | CP media row absent, total media rows unchanged `0`, no disk in vm-config, sidecar empty, config order unchanged, fixture sha unchanged |
| `wrong-owner.iso` | `600 65534:65534` | 200 | 200 | `AttachIsoMedia-9ea38b02dc2de56f1051498e7fa9ab0a` / `Failed` `ISO_MEDIA_INVALID` | `media.source_path — ISO media file is not readable read-only: Permission denied (os error 13)` | CP media row absent, total media rows unchanged `0`, no disk in vm-config, sidecar empty, config order unchanged, fixture sha unchanged |

Evidence (`negative-fixture-results.txt` sha256
`a64286e2002eab5a95f0e70ebe6037ccc3fd3dcb94a098ea23a6a5af25e30d60`;
`logs/agent.log` sha256
`78e6c44ef8bf30c0230a5c6be893e4f972140deb7c893706a5937ce64eb00c3f`;
`db/controlplane-queries.txt` sha256
`8d175e4cd4975b048f6b0a542bf3b8e9696ab97d62c4133210a083ff1f3f03f0`)
shows CP operations rows `Failed|ISO_MEDIA_INVALID` and no persisted media
state. HTTP 200 on the attach request is the async task acceptance; the
terminal task correctly failed. This closes the prior root-DAC environment gap
for the production-shape non-root runtime.

## Maintainer enablement and closure checkpoint

1. **No production token enablement was performed.** `iso-media-attach` and
   `boot-order-ordering` remain default-off and unadvertised in production.
   The only enablement was the DB-only injector against the isolated
   qualification DB, with its control flag removed and process stopped.
2. **Do not mark `boot-order-ordering` supported and do not enable it based on
   this run.** The product persisted/generated the requested disk order and CH
   received it, but both orders booted Ubuntu/`shimx64.efi`; the ISO fixture was
   not selected. Because the fixture failed partition validation and has no
   independent boot proof or archived firmware boot-manager enumeration,
   firmware-order discrimination is unproven (not evidence of a valid-fixture
   ordering bug). The UI copy `Next boot, firmware-dependent` and note that
   firmware/guest selection is not guaranteed are conservative and accurate;
   any future support claim needs a valid independently bootable fixture plus
   firmware behavior/enumeration evidence satisfying the product contract.
3. **`iso-media-attach` passed its focused default-off/enabled/DAC/UI/product
   flow in isolation**, but remains default-off and is not enabled by this
   evidence commit. Maintainers may decide separately whether to enable it;
   keeping both tokens off while the #1213 boot-order contract is unresolved is
   the conservative outcome.
4. **Issue #1213 remains open.** This docs/evidence-only commit does not close
   the issue, open a PR, push to a remote, or patch production code.
5. **Separate follow-up needed for the pre-existing browser CSP/serving
   defect** (`script-src 'self'` blocking the static build's inline bootstrap
   in direct CP/installed nginx serving). Browser evidence here is through the
   disclosed loopback screenshot proxy only.

## Gaps and explicit non-claims

1. **Firmware boot-order behavioral support is explicitly not claimed and
   discrimination is unproven.** Archived serials show Ubuntu `Boot0007`
   selected in baseline/media-first/volume-first and no ISO payload marker, but
   the fixture failed GPT/MBR validation and lacks independent boot proof or
   firmware boot-manager enumeration. This run proves only non-selection of
   that fixture, not how firmware orders a valid bootable ISO;
   `boot-order-ordering` therefore remains unqualified, disabled, and
   unadvertised.
2. **Direct control-plane/installed-edge browser qualification is blocked by
   the pre-existing CSP defect.** Browser smoke passed only through the
   repository loopback edge proxy; no production serving/router/proxy code was
   patched.
3. **Focused Wave 9 scope only.** This run does not re-execute the full Wave 8d
   matrix on candidate `c819c42a` (for example the 17-fixture malformed input
   matrix, ordinary storage coordination, alive/dead-VMM tamper probes,
   direct-kernel critical regression, duplicate/replay matrix, or all
   hardening legs). Wave 8d evidence remains prior-candidate evidence and must
   not be attributed wholesale to `c819c42a`.
4. **UI smoke does not mutate state through dialogs**; it validates gates,
   wording, dialogs, and persisted rendering. All state mutations were driven
   through the BFF API task flow.
5. **`setpriv` approximates, but does not reproduce, the full systemd service
   sandbox** (no cgroup/seccomp/`NoNewPrivs` enforcement in this harness; all
   observed `NoNewPrivs: 0`).
6. **ISO fixture validation failed and bootability is unproven.** `xorriso`
   reports a GPT entry-array overlap (`ISOHybrid` start 0, `ISOHybrid1` start
   136) and `sgdisk` reports invalid partition data, overlapping MBR partitions,
   and main-table/first-partition overlap. No standalone fixture boot or
   firmware boot-manager enumeration is archived, and all archived serials show
   only Ubuntu `Boot0007`; do not claim firmware recognized the fixture ESP or
   that the fixture was bootable. Marker/scan rationale is corrected in the
   fixture section (GRUB marker offset `6217921`; marker payload offset
   `16846848`; cloud-init scans a different needle).
7. **No ATAPI/CD-ROM/eject behavior, cloud-init editing, boot-success
   guarantee from ordering, or O4 claim.** Media remains a read-only raw virtio
   block disk; boot order remains a next-boot generated-config hint only.
8. **Qualification-only harness adaptations** (mount/net/pid isolation,
   `setpriv` non-root runtime, DB-only injector, loopback edge proxy, staged
   fixtures) were used only in the isolated lab and are not committed to this
   evidence branch.

## Teardown and host comparison

- The isolated PID/net/mount namespace exited after the run; no scoped
  Cloud Hypervisor/CHV/cap-injector/proxy processes remain, no scoped
  `/tmp/opencode/qual-1213-wave9` mount entries remain, the injector flag is
  absent, no harness `__pycache__` exists, and
  `/tmp/opencode/qual-1213-wave9-deployments` is empty.
- Harness-only teardown note: `deploy9.sh`'s `cleanup()` guard used
  `[ condition ] && return || exit`, which short-circuited the EXIT trap before
  directory removal. Namespace exit still terminated all isolated processes and
  mounts; successful deployment logs/map were verified byte-identical to
  archived evidence and the test dir was removed manually after verification.
  Failed deployment copies remain preserved under
  `/tmp/opencode/qual-1213-wave9-calibration/`. No product defect is implied.
- Host guard snapshots: before
  `/tmp/opencode/qual-1213-wave9-host-before.txt` sha256
  `1473d6f7e6b8a96e3bc358e01abe91d0411fb261c5c92c121dc3c3ec71afa9ea`
  (captured `2026-12-29T13:38:53Z`); after
  `/tmp/opencode/qual-1213-wave9-host-after.txt` sha256
  `aefb9b5565bd8c31c6b45a71d2f3ffd8c622aa1a333ca13fc2948ec56894b018`
  (captured `2026-12-29T13:44:28Z`); diff
  `/tmp/opencode/qual-1213-wave9-host-guard.diff` sha256
  `1a31f8613413272128e661d02f6c5ef0d00bcbe57ac4daeebddead5e05d40597`;
  guard script `/tmp/opencode/qual-1213-wave9/host-guard.sh` sha256
  `56d5e06fa280096529c9561a16e4460ae007a2ff79cf6059a29985c1ddb8000b`;
  pre-run process inventory
  `/tmp/opencode/qual-1213-wave9-process-inventory-pre.txt` sha256
  `8ee9446091b4930c544aa9befe22432da4421cbcd9cb6e2e5041e85b9d990cf3`.
  The diff contains only the captured timestamp, unrelated host
  `etcd`/`kube-apiserver` listener PID/port changes, and pre-existing host
  CHV control-plane/monitoring DB/WAL/SHM hash/size activity. Host CHV systemd
  PIDs `3566934`/`3566943`/`3566941`/`3567059` (CP/stord/nwd/agent) remained
  active with unchanged start times; no new host Cloud Hypervisor/lab process,
  host namespace/link/nft, or host `/etc/chv`/`/var/lib/chv` bind-mount
  residue appeared.
- Pre-existing host residue — including `/tmp/opencode/lab` Cloud Hypervisor
  PIDs `1426518`/`1426521`/`1426525`, host systemd CHV services, leaked
  `/tmp/.tmp*` fake-CH processes, and prior `/tmp/opencode/qual-1213-*`
  artifacts from other runs — was left untouched and is not attributed to this
  Wave 9 run. Candidate worktree contains only this evidence-doc change before
  commit.
