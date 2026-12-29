# Issue #1208: streamed image upload full-stack qualification (Wave 9 Lane L2, bounded evidence)

**Date:** 2026-12-29
**Issue:** #1208 (streamed image upload and reclaim)
**Candidate:** `a34553a4c4da2dcd886d674e7da45810b102dd21` (tree
`ede001aab2c18ea68be3f436f5f218198148f55e`, parents
`e8c281ae1fde6d1a1d0a696dbc98c8b095df344c` and
`7f9215aaa36f33b8b5a78f81afd53991f28b43ae`; branch
`evidence/1208-image-upload-qual`, base `origin/main@a34553a4`)

## Status and outcome

**PARTIAL bounded live evidence; #1208 remains open and is not qualified.**
The canonical attempt (attempt 3, archive
`full-20261229T121833Z`) recorded **173 PASS / 3 FAIL** across 176 live
assertions. The production-default BFF/CP -> agent -> stord upload, validation,
failure-cleanup, timeout/disconnect, restart-recovery, placement-mismatch,
delete/reclaim/replay, JSON-import, and `chvctl` compatibility scenarios
passed. **Three assertions failed on one live product defect that persisted
across 30 s periodic sweeps and subsequent control-plane restarts:**

1. An upload refused by an old agent (`qual-node-2`) with typed `501`
   `FEATURE_UNAVAILABLE` creates no artifact/temp, but its durable
   `image_upload_recovery` row remains `cleanup_pending` and never transitions
   to `released` because the cleanup `DeleteImage` call is also unsupported.
2. An upload refused by a non-local `lvm` agent configuration
   (`qual-node-3`) with typed `422` `IMAGE_LOCAL_BACKEND_REQUIRED` creates no
   artifact/temp, but its durable row also remains `cleanup_pending` because
   artifact delete requires the local stord backend.
3. The final audit consequently fails its "all upload recovery rows released
   (no nonterminal cleanup_pending leak)" assertion with those two rows. No
   hidden `.part` temp or committed artifact leaked on disk, and committed
   uploaded bytes remained within the configured 1 GiB budget; the unconfirmed
   cleanup reservations/rows did not converge.

Per the run rules, the evidence branch was not patched to make the run pass;
no production code or binary was modified, and no manual cleanup was applied.
The defect and reproduction details are recorded below for a separate fix lane
with regression tests and live requalification.

The canonical run also has disclosed blockers/gaps and therefore does not
qualify the full Wave 9 Lane L2 scope:

- **Build prerequisite (pre-L0 gap).** Standard
  `cargo build --release --workspace --locked` failed (`rc=101`) on the
  pre-existing `tungstenite 0.30.0` -> `thiserror 2.0.21` lockfile mismatch.
  A temporary one-line normalization to `thiserror 2.0.27` was used only to
  produce the release binaries (`--offline --locked`, `rc=0`) and the original
  `Cargo.lock` was restored byte-for-byte. Plan §4/§16 explicitly says
  temporary lockfile normalization is not a Wave 9 qualification build.
- **No exclusive `/dev/kvm` lab.** Host lab Cloud Hypervisor VMs (PIDs
  `1426518`, `1426521`, `1426525`) and host CHV services were active and were
  not disturbed. The matching-node1 template-clone/VM-create success and live
  image boot leg was therefore **not run**; the published artifact was checked
  readable with `qemu-img info`/`qemu-img check` and SHA-256 rather than booted.
- **Stord process restart was not exercised live.** The combined BFF/CP
  `chv-controlplane` process was restarted several times (including SIGKILL and
  startup image recovery); durable stord delete claims were inspected in the
  stord SQLite database, but the `chv-stord` process itself was not restarted.
- **Non-local delete path was not exercised end-to-end.** The CP non-local
  delete refusal (`422` `IMAGE_LOCAL_BACKEND_REQUIRED`) would retain durable
  `deleting`/`dispatched` retry state because BFF only treats `400`/`501` as a
  definitive pre-side-effect rollback; that expensive live path was left
  unqualified and disclosed.
- **Synthetic crash/race boundary states were seeded via SQLite while CP was
  stopped/SIGKILLed.** The committed-upload-before-release row, the
  dispatched-delete row, and the deleting/deleted/VM-reference race rows were
  seeded directly in the isolated CP database; no production code/binaries were
  patched. The seeded crash-window rows recovered and remain terminal in the
  final DB (`6a8b0033393a34e331f0feba47559f63` upload recovery `released`;
  `syn-del-6fdcd774dbe740cb` delete recovery `completed`; images
  `qual-crash-committed` available and `qual-crash-delete` deleted). Only the
  separate `qual-syn-*` deleting/deleted/VM-reference race rows were removed
  before the final audit (`api/synthetic-race-cleanup.json`).
- **Per-request 100 GiB cap was tested at the metadata boundary**, not by
  streaming a 100 GiB body.
- **No UI/browser qualification** was run for the WebUI upload tab; the lane
  exercised BFF HTTP, `chvctl`, CP, agent, stord, and SQLite/artifact evidence.

## High-risk disclosure

This evidence lane touches verification of the L2 streaming upload data path,
quota/budget accounting, and delete/reclaim data-loss path. The evidence branch
contains documentation only: no production code, proto/generated Rust,
migration, `Cargo.lock`, `CHANGELOG.md`, capability token, release status, or
binary was changed. Linked verification evidence is this document and its
preserved `/tmp/opencode/qual-1208-wave9-*` archives. The live defect above is
an unresolved gap and must not be read as qualified behavior.

## Candidate build and environment

| Item | Value |
|---|---|
| Host | Ubuntu 24.04.5 LTS, `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64` |
| `/dev/kvm` | present, `crw-rw---- 1 root kvm 10, 232`; **not exclusive** (host lab active) |
| Hypervisor | `/usr/local/bin/cloud-hypervisor`, Cloud Hypervisor `v53.0`, Migration Protocol Versions `0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv-qual/hypervisor-fw` (staged `/tmp/opencode/qual-1208-wave9-root/hypervisor-fw`), sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Candidate worktree | `/tmp/opencode/chv-wave9-1208-qual`, candidate head `a34553a4c4da2dcd886d674e7da45810b102dd21` (clean before this evidence document was added) |
| Build target | `/tmp/opencode/qual-1208-wave9-target`, `rustc 1.98.1 (48a229cea 2026-09-01)`, `cargo 1.98.1 (797e8a9bc 2026-08-05)` |
| Build command/provenance | build `2026-12-29T09:38:50Z`–`09:40:25Z`; `cargo build --release --workspace --locked` probe `rc=101`; temporary one-line `thiserror 2.0.21` -> `2.0.27` normalization, then `cargo build --release --workspace --offline --locked` `rc=0`; `Cargo.lock` restored `a65895170707960e3706bcf41ac9e30e331634002694f026c108524f784c5bd4` (normalized intermediate `b1fa14887d31d80d6b72c73ba9f0666ac2ffa1a45b750983b908c2b447e78793`) and worktree clean; provenance `/tmp/opencode/qual-1208-wave9-build/build-provenance.txt` sha256 `002b4ca1f97117da22d18272be0c5d16deefd8ba994fc0902ccec23a31177baa` |
| Old-node agent | copied from commit `1975d987eb3db6deb758ac439e5a3e2301375d30` to `/tmp/opencode/qual-1208-wave9-root/old-bin/chv-agent`, sha256 `a26db58b18caab4507aeef8c22adbda64d85631db861b40c35a28dc2006d48ff` (lacks upload RPC; returns `501` `FEATURE_UNAVAILABLE` on upload) |

Staged production-default binary/fixture hashes (also recorded in wrapper meta
and archive `provenance/`):

| Artifact | sha256 |
|---|---|
| `chv-controlplane` | `1313ae03111ee791af48fe6ac67e7183284fb8be48cdfc988880add23eed6606` |
| `chv-agent` | `c7f9469c2efbd403dbeba36fb56f43e848d0d091f02c24ea92413e57d7ce542e` |
| `chv-stord` | `f78be05e26e9d031e252b1f0f493c0dd514702b021f20acfc5ce00361f7220c5` |
| `chv-nwd` | `20a478a92df2080407af31a40077a21a8bd6b24b4ad3884d9a2a8e485c84c219` |
| `chvctl` | `cf6911ad82b03dd9ae391baf149154f2277347565452e0d676015c3be4d7c90` |
| `valid.qcow2` (196,616 B) | `0e7db0d4ad0a3b83d343a88d5991fc5024f7a9ec21c1d0e5f15261ebc3fd587e` |
| `valid8m.qcow2` (8,716,288 B) | `c502fd1c2e97b02d5cf5e391c2b4a7c23b0a2b2b2d8ddca26d350dada55629a4` |
| `truncated.qcow2` (98,308 B) | `0db99e25fa43e655bd6e3df6c3dea67b9e6703cdc72c8fd238e7650381a44d7b` |
| `badmagic.qcow2` (196,616 B) | `3722eb34c2cb234489993a3839438e880e6a5a559e116b76a07aa48244d986da` |
| `short.bin` (3 B) | `ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad` |

## Qualification-only harness adaptations (disclosed)

All harness files live outside the repository under
`/tmp/opencode/qual-1208-wave9-*`. No candidate source file was modified.

- `/tmp/opencode/qual-1208-wave9-launch.sh` runs inside
  `unshare --mount --propagation private --net --pid --fork --mount-proc`,
  makes mounts private, bind-mounts the host image directory read-only,
  bind-mounts isolated `/run`, `/var/lib/chv`, and `/var/lib/chv-qual` under
  `/tmp/opencode/qual-1208-wave9-root`, and brings up loopback.
- `scripts/integration/qual/deploy.sh` and `lib.sh` are byte-identical to the
  candidate copies. Extra logical nodes were configured in the isolated test
  dir: node2 (`qual-node-2`) with the old agent and local stord; node3
  (`qual-node-3`) with the new agent and a parse-only `lvm` `stord_config_path`
  (`backend_type = "lvm"`, `lvm_volume_group = "qual-vg"`) while its actual
  `chv-stord` is local; node4 (`qual-node-4`) new local agent/stord. All four
  nodes enrolled; node4 reached observed `TenantReady`/`Healthy` with fresh
  periodic inventory (`cpu_count=32`, `memory_bytes=66864021504`).
- The crash-window committed-upload/dispatched-delete boundary and
  deleting/deleted/VM-reference race rows were seeded with direct SQLite edits
  while the isolated CP was stopped/SIGKILLed; no production code/binaries were
  changed. The seeded crash-window rows recovered and were left terminal in the
  final DB (`released`/`completed` and the `qual-crash-committed`/`qual-crash-delete`
  image rows); only the separate `qual-syn-*` race rows were deleted while CP
  was stopped before the final audit (`api/synthetic-race-cleanup.json`). The
  two `cleanup_pending` rows belong to the live old-node/non-local refusal
  defect and were intentionally not manually cleaned.
- Each wrapper run archives logs, isolated DB backups/dumps, stord artifact
  listings/hashes, harness scripts, launch/build/host-guard provenance, and
  preserves failed deployment trees outside the repo. Attempt 1/2 evidence
  directories were left immutable when later attempts ran.

Harness script hashes for canonical attempt 3:

| Script | sha256 |
|---|---|
| `full-matrix.sh` | `785fab453767498d3fa5cffe4a6892c2a661c436aa06dfcd9fa14e9c804c399b` |
| `qualification.py` | `ad2e45a231fed1e372fb89ff3e0da21f3bc608750d147328c970086ce3312d94` |
| `q_common.py` | `b9c9d891c41921ef96bd43c6e99da4e7864846e1449de84362d5b200fbc599ba` |
| `q_part1.py` | `b5bfa921b322b4664b4921b1b06e150d806831298ff0274d110f6e924b924b1d` |
| `q_part2.py` | `a9cf30fbd3c5facfbd2c1eec31f7a7038efdf1f64349b5769ed08299b12fd40f` |
| `run.sh` (wrapper) | `29b7f67c61faed35af60639317cdbda3a8086d4702e651950ca1497e5eece27e` |
| `launch.sh` | `f1b08713c097c99f5348dea2eeb7dcd16a5d80bc235cecc4c4a5ac9a7d09bd74` |
| `host-guard.sh` | `8174b3dc3f53aef676ce612fb373617dedd56a6ca2b7bd8ffd20b6be69ac9ade` |
| candidate `deploy.sh` | `a728a9ae7a8207370bac048d1ac5430c6351ab73f8f4373146bcb3417b61390a` |
| candidate `lib.sh` | `941a2729a09a835d031a814b0cb91ce7c138ec949b0ef9f069befec44ecb68d7` |

## Executed command and attempt history

Wrapper command (attempt 3, started `2026-12-29T12:18:11Z`, finished
`12:23:16Z`, `deploy_rc=1`):

```bash
timeout 1100 bash /tmp/opencode/qual-1208-wave9-run.sh
```

The wrapper ran the host guard, staged binaries/fixtures, invoked the isolated
qualification command, guarded the host after the run, and archived evidence:

```bash
GUEST_IMAGE=noble-server-cloudimg-amd64.img \
QUAL_REPO=/tmp/opencode/chv-wave9-1208-qual \
unshare --mount --propagation private --net --pid --fork --mount-proc \
  /tmp/opencode/qual-1208-wave9-launch.sh \
  bash -c "cd '/tmp/opencode/chv-wave9-1208-qual' && exec bash scripts/integration/qual/deploy.sh --binary-dir /var/lib/chv-qual/bin --exec /tmp/opencode/qual-1208-wave9-harness/full-matrix.sh"
```

| Attempt | Archive under `/tmp/opencode/qual-1208-wave9-artifacts/` | Window (UTC) | Result | Disposition |
|---|---|---|---|---|
| 1 | `full-20261229T120215Z` | `12:01:54Z`–`12:08:25Z` (qual finished `12:08:19Z`) | `total=124 passed=108 failed=16`, `qualification_rc=1` | Preserved. 13 harness-only failures (JSON request body content-type/readiness, validation ordering/residue timing, in-flight ID capture, wrapped error wording, and two `TypeError("'str' object cannot be interpreted as an integer")` scenario exceptions in `d2/delete` and `json/chvctl`) plus 3 assertions for the product `cleanup_pending` non-convergence. |
| 2 | `full-20261229T121243Z` | `12:12:19Z`–`12:17:36Z` (qual finished `12:17:19Z`) | `total=176 passed=163 failed=13`, `qualification_rc=1` | Preserved. 10 harness-only failures from missing JSON `Content-Type` on bodyless `DELETE` (415 CSRF) and cascading delete/deleted-race/key-reuse assertions, plus the same 3 product `cleanup_pending` assertions. |
| 3 (canonical) | `full-20261229T121833Z` | `12:18:11Z`–`12:23:16Z` (qual finished `12:23:09Z`) | `total=176 passed=173 failed=3`, `qualification_rc=1` | Canonical evidence below. All remaining failures are the live old-node/non-local `cleanup_pending` defect and its final-audit assertion. |

Preserved attempt archive hashes:

| Archive | `result-summary.txt` | `qualification.log` | `live-run.log` | `wrapper-meta.txt` | `db/controlplane.db` |
|---|---|---|---|---|---|
| Attempt 1 | `4b165b00450c86d2d8b0e1e7c8fb9d7639dae535aefed76f852e9176e78ea8f9` | `b181ccb97ae053deb204f2719ffcbc067d0dc162cec8464f7330a3f2a23cb8cb` | `1cb13c81410e7020548654cbfbbbeb6d3c28e535ce94841a7c3495ebd4e2da45` | `eb27f89024860749698e6d73319a17fbbffceff02bd2a45db1a6925a0f24d50d` | `e32235820634906b6f3e2d6adaeae0b0ca97e282e7cf3afbb29882f47fa3e052` |
| Attempt 2 | `cbc984f2a019ea94b018f6d94f44227b69699a65dbb48b990e38f363d7547bea` | `cc7105074fee4391377b6445c07b84567b90dabbc1be5cbc5f200ef51efd2430` | `73a9261c3014a0c9ec6941381f43405c804a76df08cb45663005c9d8e0f26702` | `0b5bc9e6229426f6928daf9f19aba0c1c27ce1a455c73937acc124c90968876f` | `1920d88891461ae60f577a365f56edb27d31098288c0c8a04591bc689e884d0f` |
| Attempt 3 | `73934b0b5497c970f4c0cbd477585f59d9ad76ba721dc7956820e982942322a2` | `fb2a72c0a43f2582c36abb5f445facf4921ef5757c1e529770297a60ef55568c` | `db4e4f3c502d86bc6577d72ef280993c8cc749c206278a40ae5e8d3da8b6d129` | `b2058f110c0ada2860486f2bceeb44986f32066c241935fb504874ab62a940f5` | `63d452d8cd470641bbdc1e65374c4b9450e0f6bd346d46691622c3afe57a089c` |

Failed deployment trees are preserved under
`/tmp/opencode/qual-1208-wave9-artifacts/failed-deployment-chv-qual-failed-chv-qual-lqDtLq`
(attempt 1), `...-KZTYEm` (attempt 2), and `...-QOTBng` (attempt 3), and under
the isolated root
`/tmp/opencode/qual-1208-wave9-root/deployments/chv-qual-failed-*`; they are
outside the repository and do not include host deployment state.

## Canonical attempt 3 evidence hashes

Archive `/tmp/opencode/qual-1208-wave9-artifacts/full-20261229T121833Z`
(199 files, 4.2 MiB):

| Artifact | sha256 |
|---|---|
| `result-summary.txt` | `73934b0b5497c970f4c0cbd477585f59d9ad76ba721dc7956820e982942322a2` |
| `result-summary.json` | `1ffa5e520519717eeb6d0848c7010a052540dc782f1c5d0210d19ce423fdd0ce` |
| `result.txt` | `9b894b8a1692c2f5c1b6cdf6894d553232b5f05c0b7b193470e337732d868605` |
| `qualification.log` | `fb2a72c0a43f2582c36abb5f445facf4921ef5757c1e529770297a60ef55568c` |
| `live-run.log` | `db4e4f3c502d86bc6577d72ef280993c8cc749c206278a40ae5e8d3da8b6d129` |
| `wrapper-meta.txt` | `b2058f110c0ada2860486f2bceeb44986f32066c241935fb504874ab62a940f5` |
| `state.json` | `af485e2f1069169ea68c983a88546818d804c8a321d9ba60ac0e3057eff6c882` |
| `db/controlplane.db` | `63d452d8cd470641bbdc1e65374c4b9450e0f6bd346d46691622c3afe57a089c` |
| `db/stord.db` | `3cd86ca3e14c0b643045d22de6d4dd1e86548c89d312bf3d595f87808ef2fb96` |
| `db/stord2.db`, `stord3.db`, `stord4.db` | `0d550589bd77c762587378b42034cee862d4822999ff26d59137b4d457edb5a5` |
| `db/images.txt` | `ea5c6c6dab515fdd42c1df8dac067f379f2cc7b53c6aad41aa97b7cdec939245` |
| `db/image_upload_recovery.txt` | `c80096ca33fb8fea3fb3a12d8fb775074d7b251ac5ca6578e4e9b487a2bf6d9e` |
| `db/image_delete_recovery.txt` | `a769e7bcd87373ac71a3bf97d663a0f33ec8e9501a5fb9503bd180a29d9b37e0` |
| `db/image-operations.txt` | `6749125a48138b87cff06e5f6560be830ade7ccafa6b28b13e73a19a6babe971` |
| `db/final-audit-notes.txt` | `97be54580b6639a19d3eef275030caec6d54f27b30f64a02b1e64d07dba46e43` |
| `stord/images.listing` | `2de936bccf41365b3daeb31d8f9f6603a42facd7a663c791a98eb3a2267c243a` |
| `stord/images.sha256` | `0e8cd5e56c52d7eaee01e2b28016771ebee61fc637a47b6297ae38fe2070a952` |
| `stord2/images.listing`, `stord3/images.listing`, `stord4/images.listing` | `0839927d76611775078bead70b96eada0de715c0dba93d5610aa74f5a956944f` |
| `logs/controlplane.log` | `ca35a490bba13dce0ff9397cf7dc237dc7fd101fa340740c995bc333611ff707` |
| `logs/agent.log` | `1b955e7bd5760f7a6d58f186f744ccb65e1dc540e398a44e22df3cebfc6645a7` |
| `logs/agent2.log` | `42f4395d0e09a4149d9daed815152ae15e6a5512a4727099e2e25bd0a2eff32f` |
| `logs/agent3.log` | `4524e42b26b1e9dcab9c40db036f9cfdbfc5ab247ec454a7409072cdacb12fcf` |
| `logs/agent4.log` | `a660cfaa9c175c9fd786f18cccbcc9399ec2a59dc56f2e74ba369911bcea3ad1` |
| `logs/stord.log` | `24b97fafa2aaadf887983b08d126ede239bd2e2ab62a2e308eaeac59d0a48e92` |
| `logs/stord2.log` | `557454605815406710d2001fab21c50b3a6cdb590c17fa8823b5d4a1c249f64e` |
| `logs/stord3.log` | `dc08a5231a8b25af2bbe64a6697f645b741e398745b2764ff5ac4603c580c5f1` |
| `logs/stord4.log` | `4a166546785b406268088389d2c7fda7bc2ffe274486a42de70795fe1b1edc6f` |
| `host/host-info.txt` | `c8b0122150a92ec4a616a3f5951034b3ff5e276114d1b87d0c038cacdfaa5383` |
| `host/qual-1208-wave9-host-guard-pre-run.txt` | `844ff4a441e22fa44488049dbd3063d9d3989fe700f74c769e29f50049ab8162` |
| `host/qual-1208-wave9-host-guard-after.txt` | `3115443e428b5aece7c9fc00b3876f65c5bb268c3e62e2cb554af7b89e637d618` |
| host guard diff | `068474e9328914dc34ffd2b5c57801c65164e5f7dff100cb1b45c9f363447b89` |
| `provenance/build-provenance.txt` | `002b4ca1f97117da22d18272be0c5d16deefd8ba994fc0902ccec23a31177baa` |
| `provenance/staged-hashes.json` | `8ed7601f63a4244d41e1c05e5b9a0268b345e28d7d6bccc88f3791c4b0c4a0f4` |
| `provenance/fixtures.sha256` | `a49194d7a6da1fba552cbd3b0a80b5885a9e9afad3607cbf842e3909d9f88bf9` |

Key API/evidence files in the same archive:

| File | sha256 |
|---|---|
| `api/old-node-upload.json` | `a7b2c120b233a47a2c1e1aeadfe8672f5748c67c6fca3c5067c73c5631cf9781` |
| `api/nonlocal-upload.json` | `e3454507a88538fce91bdeedd04b772d6c08a471e68827776842a6ed81920b93` |
| `api/old-node-recovery-convergence.json` | `abc04307f4b97e77503a01ac300275cecea3f26bd41cca2e7bd8456afafd1751` |
| `api/nonlocal-recovery-convergence.json` | `22b7b95b903a30db86b2b63a4e930c2889e5067fe5102cfa7fcf7fdec6afe6b1` |
| `api/qemu-img-info-valid8m.txt` | `bf2e94cc311a80ac1629835a05ab6bdd67b804e684a5a300a92975e1e6afee4d` |
| `api/qemu-img-check-valid8m.txt` | `21e771c48212cea7631b5ed6005dee3eb85b2afbd4a8f3015592b67948d138c3` |
| `api/crash-recovery-audit-row.json` | `2af4911d3f4740b3ccbac871c4ab3e5d27569141d13adffec2cf1d446d6247e7` |
| `api/crash-seeded-state.json` | `627effd01f89559124376f5904b8d3b4b21b464d9f5eaae1bca8831e6ea10802` |
| `api/synthetic-race-seeded.json` | `5542040e36ca1720cbf91ad11962892c342b9de5366c25f20497f69ada820a54` |
| `api/synthetic-race-cleanup.json` | `489665448679222711f36c68710298926b052b08b313b91b749404d8f2b4dd4d` |
| `api/delete-stord-claim.json` | `4ee8fb6dfa337d6bc96e21022c01dadb1f33a038ecd9b859b9ab8dd01bedde44` |

Final isolated state (attempt 3): `images_total=8`, `images_available=4`
(`ubuntu-noble` baseline, metadata-only `qual-json-import`, committed
`qual-upload-success` 8,716,288 B, committed `qual-crash-committed` 196,616 B),
`images_deleted=4`, `images_deleting=0`, committed bytes `8,912,904` of
`1,073,741,824`. `image_upload_recovery`: 17 `released` + 2 `cleanup_pending`
(19 total; the two defect rows below), `cleanup_confirmed=0`.
`image_delete_recovery`: 4 `completed`, 0 nonterminal. Operations: 2 keyed
`ImageUpload` `Succeeded`, 2 `ImageDelete` `Succeeded`. Node1 stord has exactly
two artifacts (`917c19440de32691f254872c78faed25.qcow2` sha256 `c502fd1c...`
and `efef49eb18e276f121471ebbcd28b94a.qcow2` sha256 `0e7db0d4...`), node2/3/4
image dirs are empty, and no node has `.part`/hidden temp entries.

## Scenario matrix (canonical attempt 3)

| Area (plan §7 requirement) | Assertions | Outcome | Observed evidence / gaps |
|---|---:|---|---|
| Baseline/provenance/status | 11 PASS | PASS (with pre-L0 gap) | Candidate SHA matches provenance; production-default binary hashes match; provenance records lockfile normalization disclosure; node1 `TenantReady`, fresh health, `chvctl health`, metadata-only `ubuntu-noble` row, empty temp baseline. Pre-L0 lockfile normalization remains an explicit build gap. |
| Auth/CSRF/malformed multipart | 6 PASS | PASS | Missing bearer 401; multipart missing/empty `x-csrf-token` 403 `CSRF_REJECTED`; non-JSON content type 415 `CSRF_REJECTED`; JSON route passes CSRF; malformed multipart 400 `BAD_REQUEST`. |
| Pre-dispatch upload validation | 26 PASS | PASS | Missing/invalid/unsafe metadata, missing/zero/over-cap `expected_size_bytes`, bad format, bad/disagreeing SHA-256, duplicate/oversized fields, invalid idempotency key, unknown node, missing file and trailing field refusal all typed 400/404 before side effects; no image/recovery/artifact residue from pre-dispatch refusals; trailing-field stream created one recovery row that reached `released` with no artifact/temp. Over-cap tested at metadata boundary (`107374182400` B cap), not a 100 GiB body. |
| Node headroom | 6 PASS | PASS | 512 MiB tmpfs mounted over node1 stord images dir caused 507 `INSUFFICIENT_STORAGE` with stord/agent prefix and exact headroom detail; recovery `released`; no temp/artifact; tmpfs removed. |
| CP config seed/budget restart | 5 PASS | PASS | CP stopped gracefully, config added agent socket pattern/1 GiB budget, CP restarted and became ready; cleanup of budget rejection rows passed. |
| Global budget and in-flight reservation | 8 PASS | PASS | Over-budget 1,073,741,825 B request refused 507 with exact committed/in-flight/requested/budget message; recovery `released`; concurrent in-flight refusal accounted for upload A; A succeeded and B refusal released; no temp/artifact residue after cleanup. |
| Successful streamed upload, artifact validation, replay/idempotency | 10 PASS | PASS (readability, not boot) | `valid8m.qcow2` upload 200; canonical response/metadata row (`source_url` bare path under node1 `stord/images/<image_id>.qcow2`, size, SHA-256, node, format, available); only one 0600 artifact at expected path; `qemu-img info`/`qemu-img check` readable (`file format: qcow2`, `No errors were found on the image`); recovery `released`; same-key replay returned recorded metadata with no new artifact; same-key different metadata refused 409 `IDEMPOTENCY_CONFLICT`. Not booted (KVM exclusivity gap). |
| Failure cleanup (oversize/short/magic/checksum) | 12 PASS | PASS | Oversize 422 `IMAGE_SIZE_MISMATCH`; truncated short stream 422 `IMAGE_SIZE_MISMATCH`; bad magic 422 `INVALID_IMAGE_FORMAT` with `qcow2 magic` detail; SHA-256 mismatch 422 `IMAGE_CHECKSUM_MISMATCH` with exact wrapped message; all four cleanup recovery rows reached `released` and left no temp/committed artifact. |
| 60 s idle timeout and client disconnect | 8 PASS | PASS | Stalled file stream returned 408 `UPLOAD_CANCELLED` exact `timed out waiting for image bytes`; recovery `released`; active temp observed during streaming then hard client disconnect cleaned temp/artifact, recovery `released`, no residue. |
| Crash-window recovery across CP SIGKILL/restart | 18 PASS | PASS (synthetic boundary seeded) | Optional-SHA upload A and deletion target B succeeded; upload C streamed with durable row + temp, CP SIGKILLed, row remained nonterminal; synthetic committed-A and dispatched-delete-B boundary states seeded while stopped; CP restart/startup recovery released C and committed A, preserved A metadata/artifact, completed dispatched delete B with artifact removed/metadata deleted, wrote system-attributed recovery audit row (`system:image-delete-recovery`, `system_recovery`, requested_by `qual-admin`), committed stord delete claims, and post-restart upload/delete succeeded under budget. Seeding disclosed; stord process not restarted live. |
| Extra logical nodes and enrollment | 7 PASS | PASS | Node2 old agent, node3 lvm parse-only config, node4 new local stord sockets up; all enrolled in DB + agent cache; node4 observed `TenantReady`/`Healthy` with fresh inventory/health. |
| Target node required/persisted/selected; old-node refusal | 3 PASS / 1 FAIL | FAIL (recovery) | `node_id` required/preflight 404 unknown; successful upload persisted/selected node1; node2 old agent upload refused 501 `FEATURE_UNAVAILABLE` exact message `agent image RPC failed: code: 'Operation is not implemented or not supported'`; no node2 artifact/temp. **FAIL:** recovery row `42b6263c6243bf84546f94d3c9ae4d0e` remained `cleanup_pending` after periodic sweeps and CP restarts (last error `delete_image failed: code: 'Operation is not implemented or not supported'`; convergence snapshot `lease_generation=2`, final persisted DB `lease_generation=4` after later startup-recovery attempts). |
| Non-local backend refusal | 3 PASS / 1 FAIL | FAIL (recovery) | Node3 `lvm` upload refused 422 `IMAGE_LOCAL_BACKEND_REQUIRED` exact message `IMAGE_LOCAL_BACKEND_REQUIRED: streamed image upload requires the local stord backend; node backend is 'lvm'`; no node3 artifact/temp. **FAIL:** recovery row `555cfc6d99e5b470a9eddd03955e51de` remained `cleanup_pending` after sweeps/restarts (last error `image artifact delete requires the local stord backend; node backend is 'lvm'`; convergence snapshot `lease_generation=2`, final persisted DB `lease_generation=4` after later startup-recovery attempts). Non-local delete path not exercised end-to-end (disclosed limitation). |
| D2 placement mismatch, reference protection, delete/reclaim/replay | 21 PASS | PASS (matching-node success skipped) | Dedicated node1 upload/template creation; template clone on node4 refused 409 `IMAGE_NODE_MISMATCH` exact message and zero VM/desired/placement/volume rows; VM create on node4 refused 409 `IMAGE_NODE_MISMATCH` exact message and zero VM/desired/placement/volume/operation rows; referenced delete refused 409 `IMAGE_IN_USE` exact counts and left image/artifact/no rows; template deletion succeeded; unreferenced delete returned canonical fields, removed node1 artifact, soft-deleted metadata; delete recovery `completed` with artifact flags and operation `Succeeded`; stord durable delete claim `committed` with `existed=1`; same-key replay `replayed`/`artifact_replayed` true same operation; key reuse different image refused 409 `IDEMPOTENCY_CONFLICT` exact operation id; header/field mismatch 400; invalid key 400; already-deleted 404; template/VM create against deleted image refused 409 `IMAGE_NOT_FOUND` exact messages. **SKIPPED:** matching-node1 template clone/VM create success and live boot (no exclusive `/dev/kvm`). |
| JSON import and `chvctl` compatibility | 8 PASS | PASS | JSON `POST /v1/images/import` metadata-only (`node_id`/size/checksum null, lowercase arch, canonicalized source URL); duplicate canonical source 409 exact; `chvctl image import --url`, list, and metadata-only delete with `--yes` succeeded, delete recovery had no artifact flags, source file bytes/hash untouched. |
| Synthetic deleting/deleted/VM-reference race rows | 11 PASS | PASS (synthetic rows seeded) | While CP stopped, seeded deleting/deleted images, templates referencing them, and a `vms`/`vm_desired_state` reference; after restart: deleting delete 409 `IMAGE_DELETE_IN_PROGRESS` exact, template create/clone/VM create with deleting image 409 `IMAGE_DELETE_IN_PROGRESS` exact, deleted template/VM create/clone 409 `IMAGE_NOT_FOUND` exact, VM-referenced delete 409 `IMAGE_IN_USE` exact counts and no delete recovery row. Separate `qual-syn-*` race rows removed while CP stopped (`api/synthetic-race-cleanup.json`) and CP restarted before final audit; seeded crash-window rows remained terminal. |
| Final ownership/budget/artifact/DB audits | 10 PASS / 1 FAIL | FAIL (recovery rows) | No temp/hidden entries on all nodes; every available streamed image artifact present; no deleted artifact present; available artifact SHA-256 matches persisted checksum; committed bytes 8,912,904 <= 1 GiB; all 4 delete recovery rows `completed`; no `ImageDelete` operation left `Running`. **FAIL:** two `cleanup_pending` upload recovery rows nonterminal (defect above). |

**Total: 176 assertions, 173 PASS, 3 FAIL.**

## Live defect: upload refusal cleanup recovery does not converge

- **Symptom/location:** BFF upload failure cleanup/recovery in
  `crates/chv-webui-bff/src/handlers/images.rs` (recovery sweep logs
  `image upload recovery attempt failed; retry remains durable ... phase=cleanup_pending ... Internal("durable image upload cleanup not confirmed; retry retained")`).
- **Old-node `501` reproduction (node2):** start the
  `1975d987` `chv-agent` against a local `chv-stord` and enroll it; perform a
  valid multipart upload to that node. The upload returns 501
  `FEATURE_UNAVAILABLE` with message
  `agent image RPC failed: code: 'Operation is not implemented or not supported'`
  and node2 `stord2/images` remains empty. The BFF creates recovery operation
  `42b6263c6243bf84546f94d3c9ae4d0e` (image
  `6a06fb4eec968ed8a48760cd4306f4d4`); it transitions to `cleanup_pending` with
  `last_error`:
  `failed to reclaim image artifact after upload failure; retaining upload reservation: ClusterApi { status: 501, code: "FEATURE_UNAVAILABLE", message: "delete_image failed: code: 'Operation is not implemented or not supported'" }`.
  It remained `cleanup_pending` across repeated 30 s sweeps (observed
  `12:22:20.025999Z`, `12:22:50.031548Z`, and startup recovery at
  `12:23:08.031474Z` and `12:23:08.873483Z` across two subsequent CP
  restarts); the convergence snapshot recorded `lease_generation=2`, and the
  final persisted DB records `lease_generation=4` after those later
  startup-recovery attempts. No artifact/temp exists.
- **Non-local `422` reproduction (node3):** start a new agent whose
  `stord_config_path` parses as `backend_type = "lvm"` /
  `lvm_volume_group = "qual-vg"` (actual stord local) and perform the same
  upload. It returns 422 `IMAGE_LOCAL_BACKEND_REQUIRED` with exact message
  `IMAGE_LOCAL_BACKEND_REQUIRED: streamed image upload requires the local stord backend; node backend is 'lvm'`
  and node3 `stord3/images` remains empty. Recovery operation
  `555cfc6d99e5b470a9eddd03955e51de` (image
  `7dd8b1b6cad42992c72abd1b052bbe8e`) transitions to `cleanup_pending` with
  `last_error`:
  `failed to reclaim image artifact after upload failure; retaining upload reservation: ClusterApi { status: 422, code: "IMAGE_LOCAL_BACKEND_REQUIRED", message: "IMAGE_LOCAL_BACKEND_REQUIRED: image artifact delete requires the local stord backend; node backend is 'lvm'" }`.
  It likewise never releases despite periodic sweeps and the same CP restarts
  (startup recovery logged at `12:23:08.032683Z` and `12:23:08.874697Z`); its
  convergence snapshot recorded `lease_generation=2` and the final persisted DB
  records `lease_generation=4` after those later startup-recovery attempts,
  with no artifact/temp.
- **Observed impact:** final audit fails nonterminal recovery check; the rows
  and unconfirmed cleanup reservations remain durable and retry forever for
  typed pre-side-effect refusals whose node/backend cannot service
  `DeleteImage`. No disk leak was observed, but truthful terminal status and
  reservation convergence are not met for these refusal paths.
- **Fix-lane follow-up:** implement a disclosed production fix with regression
  tests for old-node/non-local upload refusal cleanup semantics (e.g.
  distinguishing confirmed pre-side-effect refusal/absence from a dispatched
  reclaim where safe) so durable recovery converges and budget/reservation
  bookkeeping is truthful, then requalify live. This evidence branch did not
  patch source/binaries and did not manually release/delete these rows.

## Related gaps and non-claims

1. **Not qualified / issue open.** `#1208` is not closed; this bounded run is
   not full readiness, release, or capability qualification.
2. **Pre-L0 build gap.** The binaries were built with a temporary one-line
   `Cargo.lock` normalization because standard `--locked` failed on the
   pre-existing `thiserror` mismatch; the lockfile was restored byte-exact.
   Plan §16 excludes this from a standard qualification build; requalify on a
   clean L0 worktree with `cargo build --release --locked`.
3. **No exclusive `/dev/kvm` / no live boot.** Host lab VMs and host CHV
   services stayed active. Matching-node1 template clone/VM create success and
   live image boot were not run; `qemu-img info`/`check` proves readable qcow2
   structure and checksum for the 8 MiB artifact only, not bootability on CH.
4. **Stord restart not live.** Combined BFF/CP process restart and startup
   recovery were exercised; `chv-stord` process restart recovery is
   code/unit-supported only here, although durable stord claims were inspected.
5. **Non-local delete path unqualified.** End-to-end non-local delete was
   intentionally skipped because CP `422` refusal would leave durable
   `deleting`/`dispatched` retry state; only upload refusal was exercised.
6. **Synthetic boundary/race rows disclosed.** Crash-window committed/dispatched
   and deleting/deleted/VM-reference rows were SQLite-seeded while isolated CP
   was stopped/SIGKILLed; this is not a live timing/fault-injection proof of
   those races beyond the observed recovery paths.
7. **Bounded validation scope.** 100 GiB cap was checked at the metadata
   boundary; no 100 GiB body upload; no UI/browser, cross-node replication,
   resumable/raw upload, capability token, or new `chvctl image upload` verb
   was exercised. No production code, proto/generated Rust, migration,
   `Cargo.lock`, `CHANGELOG.md`, capability token, release status, or binary
   was changed by this evidence branch.

## Teardown and host comparison

- Attempt 3 teardown left no isolated `qual-1208-wave9` process, no
  `/tmp/opencode/qual-1208-wave9` mount residue, and no new host
  namespace/nft/mount entries; host `/var/lib/chv-qual/deployments` contains
  only pre-existing entries. Isolated failed deployment
  `chv-qual-failed-chv-qual-QOTBng` was preserved under the isolated root and
  archived outside the repo; host lab Cloud Hypervisor PIDs
  `1426518`/`1426521`/`1426525` and host CHV service PIDs
  `3566934`/`3566943`/`3566941`/`3567059` remained unchanged.
- Host guard snapshots for attempt 3: pre
  `/tmp/opencode/qual-1208-wave9-host-guard-pre-run.txt` sha256
  `844ff4a441e22fa44488049dbd3063d9d3989fe700f74c769e29f50049ab8162`
  (captured `2026-12-29T12:18:10Z`); after
  `/tmp/opencode/qual-1208-wave9-host-guard-after.txt` sha256
  `3115443e428b5aece7c9fc00b3876f65cbb268c3e62e2cb554af7b89e637d618`
  (captured `2026-12-29T12:23:16Z`); diff
  `/tmp/opencode/qual-1208-wave9-compare/run3-host.diff` sha256
  `068474e9328914dc34ffd2b5c57801c65164e5f7dff100cb1b45c9f363447b89`.
  Diff shows only the captured timestamp and pre-existing host-service
  `monitoring.db-wal` size activity; no new host Cloud Hypervisor process, no
  host CHV service PID/start-time change, and no new host deployment/mount/
  namespace residue.
- Pre-existing unrelated host residue (host systemd CHV services, prior
  `/tmp/opencode/lab` Cloud Hypervisor VMs, and leaked `/tmp/.tmp*` fake-CH
  processes from other worktrees) was left untouched and is not attributed to
  this run. Candidate worktree remained clean (`git status --porcelain` empty)
  after all attempts and before this evidence commit.

## Dated requalification after cleanup-refusal fix (2026-12-29)

**Date:** 2026-12-29
**Issue:** #1208 (streamed image upload and reclaim)
**Candidate:** `2cc9c7e6b757353de729d06a9b02c3995067a3b5` (tree
`5f784bc76d661d333256331eba34ed484aa080c4`, parents
`c434d30bd43475e4c2cfb410595303135dc50a4d` and
`1b78ae0d3b913aad4248e42ca73454dc4d7d8e62`; branch
`evidence/1208-upload-requal`, base `origin/main@2cc9c7e6`)

**Relation to prior evidence:** additive requalification after PR #1341
(`fix(#1208): harden image refusal cleanup and delete recovery`, commit
`1b78ae0d`, merge `2cc9c7e6`) merged on top of the prior PR #1340 evidence
(merge `c434d30b`, recorded above). The prior partial evidence above is
retained unchanged; this section does not rewrite it. **Status: PASS in this
bounded live requalification; #1208 remains open and is not full readiness,
release, or token qualification.**

### Result and scope

The canonical requalification run recorded **176/176 PASS, 0 FAIL**
(`total=176 passed=176 failed=0`, `qualification_rc=0`, `deploy_rc=0`) across
a single bounded live attempt on a clean standard-`--locked` build. The two
formerly failing refusal paths now converge and release:

- **Old-node `501 FEATURE_UNAVAILABLE` upload refusal (`qual-node-2`):** the
  upload was refused with no node2 artifact/temp; recovery row
  `e50433293f058d2f92683c19fca37713` (image
  `6e118ffc3941c4f0995fb6312dc7b074`) transitioned to `released` with
  `last_error=null` and `lease_generation=0` (`13:56:45.630Z`), confirmed by
  the recovery convergence check (it allows up to 65 s for a periodic sweep;
  the row was already `released`) and final audit.
- **Non-local `lvm` `422 IMAGE_LOCAL_BACKEND_REQUIRED` upload refusal
  (`qual-node-3`):** the upload was refused with exact message and no node3
  artifact/temp; recovery row `0596c3f9a13d9087d0e1a937cd124fd7` (image
  `a87c7ab31eb3459c509f01b6076d86ed`) transitioned to `released` with
  `last_error=null` and `lease_generation=0` (`13:56:45.639Z`).
- Final isolated state: `images_total=8`, `images_available=4`,
  `images_deleted=4`, `images_deleting=0`; committed uploaded bytes
  `8,912,904` of `1,073,741,824`; all **19/19** `image_upload_recovery` rows
  `released` (0 `cleanup_confirmed`, 0 nonterminal), all **4/4**
  `image_delete_recovery` rows `completed` (0 nonterminal); node1 stord has
  exactly two available artifacts matching their persisted SHA-256
  (`749cff6691e8e7b23a1bd848eeb0a5ea.qcow2` and
  `ecdcf39694c271284ae35b39ef7fd8cd.qcow2`), node2/3/4 image directories are
  empty, and no node has `.part`/hidden temp entries.

**High-risk disclosure:** this requalification covers the streaming image
upload data path, quota/budget and in-flight reservation accounting, durable
upload/delete recovery, and delete/reclaim data-loss behavior (including the
PR #1341 refusal-cleanup fix). Evidence showed no artifact/temp leak and full
reservation convergence for the previously failing refusal paths; this is a
bounded live qualification, not a release or full-system safety claim.

### Build, environment, and provenance

- **Build:** standard release build from the L0-repaired base, with no
  temporary lockfile normalization:
  `CARGO_TARGET_DIR=/tmp/opencode/qual-1208-requal-target cargo build --release --workspace --locked`
  (`/tmp/opencode/qual-1208-requal-build.sh`), `locked_rc=0`, start
  `2026-12-29T13:50:05Z`, finish `2026-12-29T13:52:48Z`; `Cargo.lock` sha256
  before/after
  `b1fa14887d31d80d6b72c73ba9f0666ac2ffa1a45b750983b908c2b447e78793`
  (unchanged); worktree status after build 0. This resolves the prior pre-L0
  build gap for this candidate; L0 lockfile repair `c819c42a` is in the base.
- **Environment:** Ubuntu 24.04.5 LTS, Linux `6.8.0-155-generic` x86_64, 32
  CPUs, 62 GiB RAM; rustc/cargo 1.98.1; Cloud Hypervisor v53.0 sha256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`;
  isolated firmware sha256
  `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`;
  old-agent `1975d987` sha256
  `a26db58b18caab4507aeef8c22adbda64d85631db861b40c35a28dc2006d48ff`;
  `/dev/kvm` `crw-rw---- root:kvm 10,232` present but exclusive KVM was not
  used because host lab VMs/services are active and must not be disturbed.
  Fixture hashes are unchanged from the prior run (`valid.qcow2`
  `0e7db0d4...`, `valid8m.qcow2` `c502fd1c...`, `truncated.qcow2`
  `0db99e25...`, `badmagic.qcow2` `3722eb34...`, `short.bin`
  `ba7816bf...`).
- **Production-default binary hashes (staged from the standard build):**

| Binary | sha256 |
|---|---|
| `chv-controlplane` | `09f837b95f3cf7fb70d307501c9ff3cbb549a792ad6173baad64921fd3b602b7` |
| `chv-agent` | `dd81a55d1dc76d64afa3f8f9da3e8cd0a5d07f16edab7b008e65062b140e43b1` |
| `chv-stord` | `3801978f5c70d8c954661242bd2b4e497a472f1be84f756b38468da5172a96cc` |
| `chv-nwd` | `0e4b28937566c659d80a47abd884456ca27972e596f169bbc8842e00f48bc05a` |
| `chvctl` | `61f439e4c7e4bce3c36be3b78fc20cad0caa96ecea217b4c4d984b601d0cae2e` |

### Executed command and run timeline

- **Exact live command:**
  `timeout 1100 bash /tmp/opencode/qual-1208-requal-run.sh`
  invoking the isolated wrapper command recorded in `wrapper-meta.txt`:
  `GUEST_IMAGE=noble-server-cloudimg-amd64.img QUAL_REPO=/tmp/opencode/chv-wave9-1208-requal unshare --mount --propagation private --net --pid --fork --mount-proc /tmp/opencode/qual-1208-requal-launch.sh bash -c "cd /tmp/opencode/chv-wave9-1208-requal && exec bash scripts/integration/qual/deploy.sh --binary-dir /var/lib/chv-qual/bin --exec /tmp/opencode/qual-1208-requal-harness/full-matrix.sh"`.
- **Timeline:** wrapper `13:52:55Z`–`13:56:54Z`; qualification finished
  `13:56:47Z`; `result.txt` finished `13:56:49Z`; `deploy_rc=0`; no other
  live qual harness was running before launch.
- **Harness adaptations (disclosed):** the qualification-only harness was
  copied under `/tmp/opencode/qual-1208-requal-*` with isolated paths and the
  baseline build-provenance assertion updated to require the standard
  `--locked` build provenance; no production code or binaries were edited.
  Contract scripts from candidate `deploy.sh` sha256
  `a728a9ae7a8207370bac048d1ac5430c6351ab73f8f4373146bcb3417b61390a` and
  `lib.sh` sha256
  `941a2729a09a835d031a814b0cb91ce7c138ec949b0ef9f069befec44ecb68d7`;
  harness `full-matrix.sh` sha256
  `71295a6c10457cff959b1762531eac49edab4a592b0b38dc7c66e7727b9aa1ba`,
  `qualification.py` sha256
  `ad2e45a231fed1e372fb89ff3e0da21f3bc608750d147328c970086ce3312d94`,
  `q_common.py` sha256
  `b9c9d891c41921ef96bd43c6e99da4e7864846e1449de84362d5b200fbc599ba`,
  `q_part1.py` sha256
  `aa49aab4742767dfe702b82509b0eaa6ae9ebe7aa307f25b207ad51bb5984778`,
  `q_part2.py` sha256
  `523840332e304a9848c3b6afd271f087d4064e1b7aa3813baa5bc2a886e86fec`.

### Scenario matrix (requalification)

| Area (plan §7 requirement) | Assertions | Outcome | Observed evidence / gaps |
|---|---:|---|---|
| Baseline/provenance/status | 11 PASS | PASS | Candidate SHA matches provenance; standard `--locked` build provenance with unchanged lock; production-default binary hashes match; node1 `TenantReady`, fresh health, `chvctl health`, metadata-only `ubuntu-noble` row, empty temp baseline. Prior pre-L0 gap resolved on this candidate. |
| Auth/CSRF/malformed multipart | 6 PASS | PASS | Missing bearer 401; multipart missing/empty `x-csrf-token` 403 `CSRF_REJECTED`; non-JSON content type 415 `CSRF_REJECTED`; JSON route passes CSRF; malformed multipart 400 `BAD_REQUEST`. |
| Pre-dispatch upload validation | 26 PASS | PASS | Missing/invalid/unsafe metadata, missing/zero/over-cap `expected_size_bytes`, bad format, bad/disagreeing SHA-256, duplicate/oversized fields, invalid idempotency key, unknown node, missing file and trailing field refusal all typed 400/404 before side effects; no image/recovery/artifact residue from pre-dispatch refusals; trailing-field stream created one recovery row that reached `released` with no artifact/temp. Over-cap tested at metadata boundary (`107374182400` B cap), not a 100 GiB body. |
| Node headroom | 6 PASS | PASS | 512 MiB tmpfs mounted over node1 stord images dir caused 507 `INSUFFICIENT_STORAGE` with stord/agent prefix and exact headroom detail; recovery `released`; no temp/artifact; tmpfs removed. |
| CP config seed/budget restart | 5 PASS | PASS | CP stopped, node2/node3/node4 enrollment certs generated, controlplane config updated to `agent_socket_pattern` placeholder and 1 GiB budget, and CP restarted. |
| Global budget and in-flight reservation | 8 PASS | PASS | Over-budget 1,073,741,825 B request refused 507 with exact committed/in-flight/requested/budget message; recovery `released`; concurrent in-flight refusal accounted for upload A; A succeeded and B refusal released; no temp/artifact residue after cleanup. |
| Successful streamed upload, artifact validation, replay/idempotency | 10 PASS | PASS (readability, not boot) | `valid8m.qcow2` upload 200; canonical response/metadata row (`source_url` bare path under node1 `stord/images/<image_id>.qcow2`, size, SHA-256, node, format, available); only one 0600 artifact at expected path; `qemu-img info`/`qemu-img check` readable (`file format: qcow2`, `No errors were found on the image`); recovery `released`; same-key replay returned recorded metadata with no new artifact; same-key different metadata refused 409 `IDEMPOTENCY_CONFLICT`. Not booted (KVM exclusivity gap). |
| Failure cleanup (oversize/short/magic/checksum) | 12 PASS | PASS | Oversize 422 `IMAGE_SIZE_MISMATCH`; truncated short stream 422 `IMAGE_SIZE_MISMATCH`; bad magic 422 `INVALID_IMAGE_FORMAT` with `qcow2 magic` detail; SHA-256 mismatch 422 `IMAGE_CHECKSUM_MISMATCH` with exact wrapped message; all four cleanup recovery rows reached `released` and left no temp/committed artifact. |
| 60 s idle timeout and client disconnect | 8 PASS | PASS | Stalled file stream returned 408 `UPLOAD_CANCELLED` exact `timed out waiting for image bytes`; recovery `released`; active temp observed during streaming then hard client disconnect cleaned temp/artifact, recovery `released`, no residue. |
| Crash-window recovery across CP SIGKILL/restart | 18 PASS | PASS (synthetic boundary seeded) | Optional-SHA upload A and deletion target B succeeded; upload C streamed with durable row + temp, CP SIGKILLed, row remained nonterminal; synthetic committed-A and dispatched-delete-B boundary states seeded while stopped; CP restart/startup recovery released C and committed A, preserved A metadata/artifact, completed dispatched delete B with artifact removed/metadata deleted, wrote system-attributed recovery audit row (`system:image-delete-recovery`, `system_recovery`, requested_by `qual-admin`), committed stord delete claims, and post-restart upload/delete succeeded under budget. Seeding disclosed; stord process not restarted live. |
| Extra logical nodes and enrollment | 7 PASS | PASS | Node2 old agent, node3 lvm parse-only config, node4 new local stord sockets up; all enrolled in DB + agent cache; node4 observed `TenantReady`/`Healthy` with fresh inventory/health. |
| Target node required/persisted/selected; old-node refusal | 4 PASS | PASS | `node_id` required/preflight 404 unknown; successful upload persisted/selected node1; node2 old agent upload refused 501 `FEATURE_UNAVAILABLE` exact message `agent image RPC failed: code: 'Operation is not implemented or not supported'`; no node2 artifact/temp; recovery row `e50433293f058d2f92683c19fca37713` converged to `released` with `last_error=null`, `lease_generation=0` by the recovery convergence check; no artifact/temp leak. |
| Non-local backend refusal | 4 PASS | PASS (delete path still unqualified) | Node3 `lvm` upload refused 422 `IMAGE_LOCAL_BACKEND_REQUIRED` exact message `IMAGE_LOCAL_BACKEND_REQUIRED: streamed image upload requires the local stord backend; node backend is 'lvm'`; no node3 artifact/temp; recovery row `0596c3f9a13d9087d0e1a937cd124fd7` converged to `released` with `last_error=null`, `lease_generation=0` by the recovery convergence check; no artifact/temp leak. Non-local delete path not exercised end-to-end (disclosed limitation). |
| D2 placement mismatch, reference protection, delete/reclaim/replay | 21 PASS | PASS (matching-node success skipped) | Dedicated node1 upload/template creation; template clone on node4 refused 409 `IMAGE_NODE_MISMATCH` exact message and zero VM/desired/placement/volume rows; VM create on node4 refused 409 `IMAGE_NODE_MISMATCH` exact message and zero VM/desired/placement/volume/operation rows; referenced delete refused 409 `IMAGE_IN_USE` exact counts and left image/artifact/no rows; template deletion succeeded; unreferenced delete returned canonical fields, removed node1 artifact, soft-deleted metadata; delete recovery `completed` with artifact flags and operation `Succeeded`; stord durable delete claim `committed` with `existed=1`; same-key replay `replayed`/`artifact_replayed` true same operation; key reuse different image refused 409 `IDEMPOTENCY_CONFLICT` exact operation id; header/field mismatch 400; invalid key 400; already-deleted 404; template/VM create against deleted image refused 409 `IMAGE_NOT_FOUND` exact messages. **SKIPPED:** matching-node1 template clone/VM create success and live boot (no exclusive `/dev/kvm`). |
| JSON import and `chvctl` compatibility | 8 PASS | PASS | JSON `POST /v1/images/import` metadata-only (`node_id`/size/checksum null, lowercase arch, canonicalized source URL); duplicate canonical source 409 exact; `chvctl image import --url`, list, and metadata-only delete with `--yes` succeeded, delete recovery had no artifact flags, source file bytes/hash untouched. |
| Synthetic deleting/deleted/VM-reference race rows | 11 PASS | PASS (synthetic rows seeded) | While CP stopped, seeded deleting/deleted images, templates referencing them, and a `vms`/`vm_desired_state` reference; after restart: deleting delete 409 `IMAGE_DELETE_IN_PROGRESS` exact, template create/clone/VM create with deleting image 409 `IMAGE_DELETE_IN_PROGRESS` exact, deleted template/VM create/clone 409 `IMAGE_NOT_FOUND` exact, VM-referenced delete 409 `IMAGE_IN_USE` exact counts and no delete recovery row. Separate `qual-syn-*` race rows removed while CP stopped (`api/synthetic-race-cleanup.json`) and CP restarted before final audit; seeded crash-window rows remained terminal. |
| Final ownership/budget/artifact/DB audits | 11 PASS | PASS | No temp/hidden entries on all nodes; every available streamed image artifact present; no deleted artifact present; available artifact SHA-256 matches persisted checksum; committed bytes 8,912,904 <= 1 GiB; all 19 upload recovery rows `released` (0 nonterminal/`cleanup_pending`), all 4 delete recovery rows `completed`; no `ImageDelete` operation left `Running`. |

**Total: 176 assertions, 176 PASS, 0 FAIL.**

### Requalification archive and evidence hashes

Archive `/tmp/opencode/qual-1208-requal-artifacts/full-20261229T135317Z`
(200 files, 4.2 MiB; symlink `full-current` points to it):

| Artifact | sha256 |
|---|---|
| `result-summary.txt` | `e606e385588de8a6924e04db89ffdb4697548b3870980be6546d2fd57364bbc3` |
| `result-summary.json` | `23cd065a528901069a4127f8151a0c3122e8ae8af52534054a609e1f1d1933fb` |
| `result.txt` | `8e269986b7a42e82f28685121379dd4ae6c9e7be4780bc8cf0ba9d4439b58e49` |
| `qualification.log` | `eaf5d75346a3611d125a4dd7c1ad6461476db8a6099d28fdf3c43a20b2d309f6` |
| `live-run.log` | `dd0f9d44903852712b7f0f2e4486f007a50644b68d5219881b6b3d63c1663d47` |
| `wrapper-meta.txt` | `c41cd23afa3aaab9ac9d7fbfe2e16b968a373d1bc64c8f690fbc812bfc077699` |
| `state.json` | `e96caed8cd8fe1b6c8c01f37ded64a9bb2645b7a53311e59524fce6c6ebcf7ad` |
| `db/controlplane.db` | `fe91d66bd7a735b0a83bcd510aa01181eafc3e238706aa2b314033e5ccb564d8` |
| `db/stord.db` | `f695b1a1080789ff19e04458468ef2b50fefb01f2e743b06a050be234489b25f` |
| `db/stord2.db`, `stord3.db`, `stord4.db` | `0d550589bd77c762587378b42034cee862d4822999ff26d59137b4d457edb5a5` |
| `db/images.txt` | `2f6f17d4e567512e35721993e9ab38c92b7d2907cb631d542ca9d5ddb2d87245` |
| `db/image_upload_recovery.txt` | `43125de1c69ba4e99d83611c613a1b093521b242781985a7c3c834709cf035e5` |
| `db/image_delete_recovery.txt` | `1b3fc04ca3fd0759131f2f26e993ff91bd1240ababf08eb0798954bb57b4bd4b` |
| `db/image-operations.txt` | `feee262654ad256260007d3bcfa2e5fd31b1e0b81871b174939e1b08481c0c68` |
| `db/final-audit-notes.txt` | `ac77a752dd44c1367c4510386718b08c775f8b8354c84a511295c86642cb9d86` |
| `stord/images.listing` | `2c96fc70be59d517519b000e11bf3c86c5ad97f0ae881fec7feb048c6041ae21` |
| `stord/images.sha256` | `8d204aa59fa270cf59572b762bd7e0da267edb59f3434297e4dbcde2adf401da` |
| `stord2/images.listing`, `stord3/images.listing`, `stord4/images.listing` | `0839927d76611775078bead70b96eada0de715c0dba93d5610aa74f5a956944f` |
| `logs/controlplane.log` | `f045e6d05c3c8dc36b3450fc01adc1b88681505265382457ce7e9adb6ae73bad` |
| `logs/agent.log` | `95c56e120ce91dd628de584b4e6f2ff61eccc2f0ac6deec49cd8123fecdfafff` |
| `logs/agent2.log` | `158bd5d201a75696d677b035d602aa64c88dda63764c32a5608085b7b5b325b8` |
| `logs/agent3.log` | `738b4e0f54b49dfcba956da93c419f4609696230301b55537149825c361af037` |
| `logs/agent4.log` | `5df7686f4a9797332013ff0c025304ffde962c16137f830414a8f69d5c90acef` |
| `logs/stord.log` | `9de3b1f121760058dcbbaadec2a179bd3b73089b550ae815bf8bca412ad63f1b` |
| `logs/stord2.log` | `85f65a88dd3b41fe48db0ad493a6671964531b2b944cafc3b70d2811e479b305` |
| `logs/stord3.log` | `bd7217f18a35ac835044302c6c4cd4a984bb8daf3de5a639fa5292b584b8a89b` |
| `logs/stord4.log` | `f2d711d8608cd99e41927665e61a0f22d2f44985bf0bb97a9d0b365136bab462` |
| `host/host-info.txt` | `61e32f33f5dea5eb4279b0f53ff359bd20efb677c4de6821100d51f0719488d2` |
| `host/qual-1208-requal-host-guard-pre-run.txt` | `048d70aeb4810ebe1303c04208c82f2f412768049f99e4714ab6e9d1d1efd207` |
| `host/qual-1208-requal-host-guard-after.txt` | `ca0540b2e3c9078173873104995420c3398f1fbf10b71b3c707592d3e264a2cb` |
| host guard diff `/tmp/opencode/qual-1208-requal-compare/host.diff` | `02e615a19813f3ba3d5b98b73dc70095f419f01e97dd2cde139353ab22eca9b2` |
| `provenance/build-provenance.txt` | `6238c8ef99792c4f344b0c136dcb79a1ff7007ab68cda75804ed1da4e9d094a2` |
| `provenance/build-locked.log` | `18f14449ab9c4897a1e7ebe7580bd9806d2fa5339a4c5accc0651401c9ed8833` |
| `provenance/binaries-staged.sha256` | `ba9ed9e4c728db8a0a4541ce432e67ed82aa1d88b8f013166549786eeecc8081` |
| `provenance/old-agent.sha256` | `03cadcacedd8807ff7b475d6dad1bedd7c8e3c57602f6048c21f89a30900f5fc` |
| `provenance/firmware.sha256` | `286661a3b022a1ae8292130527feb005d1f044a7deef1430d20f1a7b885806d8` |
| `provenance/fixtures.sha256` | `a49194d7a6da1fba552cbd3b0a80b5885a9e9afad3607cbf842e3909d9f88bf9` |

Key API/evidence files in the same archive:

| File | sha256 |
|---|---|
| `api/old-node-upload.json` | `5ab47f22ef988fa820a545925f39eb8a491b1838e91bec881007d7413d37303b` |
| `api/nonlocal-upload.json` | `5cd304acf79faf23447c20885eb007072136787a2f2eaf9c7cb7d9f50ba704c7` |
| `api/old-node-recovery-convergence.json` | `a448fa9c67028b112a3a2b91face38da599369999c126275516d862155274d37` |
| `api/nonlocal-recovery-convergence.json` | `21b5c85ec77b40aded3d2d45697e10173ee76a329637216a68235d630fb6f939` |
| `api/qemu-img-info-valid8m.txt` | `c404c7c0c9a12d0181eb1be63171c23b7c51838af191e1646de34418a19aa565` |
| `api/qemu-img-check-valid8m.txt` | `21e771c48212cea7631b5ed6005dee3eb85b2afbd4a8f3015592b67948d138c3` |
| `api/crash-recovery-audit-row.json` | `d61482b491261b474d71f6a9306bca1fc91c9018b223cfd567e261582124daee` |
| `api/crash-seeded-state.json` | `c7561d0f0d6a3cdc69c9ff5a6bfa5cef1248e8c9b7a896d32d6301453bdfcc02` |
| `api/synthetic-race-seeded.json` | `da0c3396ab8e2e82601c0897d0cadae75b38aaeef434d0b85e8c7ed0180b6d9b` |
| `api/synthetic-race-cleanup.json` | `b9780d94377432ed523587c41ac56ea3d6168c79572309022d704cef8fa1d90b` |
| `api/delete-stord-claim.json` | `a54238bffda896f6263af8b1edb9a8ecd9843c6e5f75c4d202353aaab1a541a8` |
| `api/final-artifact-audit.json` | `3aed86ab8f6a89dd721ed3713ead11273902ed69990a78479c23d987c4ee674e` |
| `api/final-operation-statuses.json` | `df27f5b98c5be8539dcb630aa92e2813af523ae9a9d251610cfa52aa5e927468` |
| `api/validation-no-residue.json` | `96fd5792b6ba838e05effd4eacb6117eb6d50842fa56897b08d7b280e0a38bcb` |
| `api/validation-recovery-rows.json` | `830cb29e349c8c4b31390f673760c6a62e048078b3e652c410afc3b694e51b8a` |

### Teardown, host guard, and remaining gaps/non-claims

- **Teardown:** `deploy.sh` completed with `deploy_rc=0`; isolated root
  `/tmp/opencode/qual-1208-requal-root/deployments` is empty (no failed
  deployment preserved), and no isolated `qual-1208-requal` process or mount
  residue remains; host `/var/lib/chv-qual/deployments` contains only
  pre-existing entries. Host lab Cloud Hypervisor PIDs
  `1426518`/`1426521`/`1426525` and host CHV service PIDs
  `3566934`/`3566943`/`3566941`/`3567059` remained unchanged.
- **Host guard comparison:** pre-run snapshot
  `/tmp/opencode/qual-1208-requal-host-guard-pre-run.txt` sha256
  `048d70aeb4810ebe1303c04208c82f2f412768049f99e4714ab6e9d1d1efd207`
  (`13:52:55Z`), after snapshot
  `/tmp/opencode/qual-1208-requal-host-guard-after.txt` sha256
  `ca0540b2e3c9078173873104995420c3398f1fbf10b71b3c707592d3e264a2cb`
  (`13:56:54Z`), diff sha256
  `02e615a19813f3ba3d5b98b73dc70095f419f01e97dd2cde139353ab22eca9b2`.
  Diff contains only the captured timestamp and sizes of pre-existing
  host-controlplane `controlplane.db` and host monitoring
  `monitoring.db-wal`; no host process/listener/PID, deployment, image,
  namespace, nft, or mount changes were introduced by this run.
- **Remaining gaps/non-claims (unchanged unless noted):** (1) `#1208` remains
  open; this bounded requalification passes the executed live matrix but is
  not full readiness, release, capability-token, or closure qualification;
  (2) no exclusive `/dev/kvm` live boot or matching-node1 template clone/VM
  create success was run because host lab VMs/services remained active;
  `qemu-img info`/`check` proves readable qcow2 structure for the 8 MiB
  artifact only; (3) `chv-stord` process restart was not exercised live
  (combined BFF/CP SIGKILL/restart and durable stord claims were inspected);
  (4) non-local delete path remains unqualified end-to-end (not exercised in
  this bounded matrix); (5) crash-window and
  deleting/deleted/VM-reference boundary rows were SQLite-seeded while
  isolated CP was stopped/SIGKILLed, not live timing/fault injection; (6) 100
  GiB cap was tested at metadata boundary only; no UI/browser,
  cross-node replication, resumable/raw upload, capability-token, or new
  `chvctl image upload` verb was exercised; (7) prior pre-L0 build gap is
  resolved for this candidate by the standard `--locked` build, and no
  production code, proto/generated Rust, migration, `Cargo.lock`,
  `CHANGELOG.md`, capability token, release status, or binary was changed by
  this evidence branch.
