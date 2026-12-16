# Disk Migration Protocol Spec (stord-to-stord)

## Purpose
Defines the block-level data transfer protocol between two `chv-stord` instances during VM migration. This is the stord-level wire companion of `live-migration-spec.md`, which covers the control plane (CP) side of orchestration: where the two overlap, that spec covers orchestration and this one covers the stream itself. The user-facing API currently enforces stop-the-world (pause-first) migration until issue #394 is proven; the wire protocol itself still carries the `pause_first` mode bit.

## Participants
- **Source stord**: reads volume blocks, tracks dirty blocks, streams data (`crates/chv-stord-core/src/migration/sender.rs`)
- **Destination stord**: creates the receiving volume, receives blocks, acknowledges (`crates/chv-stord-core/src/migration/receiver.rs`, `crates/chv-stord-core/src/migration/service.rs`)
- **Control plane / agent**: initiates the transfer via `TriggerDiskMigration`, monitors it via `GetDiskMigrationStatus`, and performs the VM-pause handshake via `ResumeDiskMigration` (`crates/chv-stord-core/src/handlers.rs`); it does not participate in data transfer

## Claimed mode / not claimed

**Claimed: quiescent-volume migration.** The protocol is correct when the
source volume receives no writes while bulk copy and dirty rounds run and the
VM is paused before finalize.

**Not claimed: concurrent-write ("live") migration** — issue #394 is the
durable record. The source dirty bitmap is populated only by stord's own
`write_block` (`crates/chv-stord-backends/src/trait.rs`), whose only product
caller is the migration *receiver* (`crates/chv-stord-core/src/migration/receiver.rs`);
there is no stord write RPC and no interception of VM/host writes to an
attached volume. On a migration source the bitmap is therefore always
all-zero, the first dirty round converges at 0 immediately, and the
dirty-sync machinery is effectively a no-op. There is also no post-pause
final sweep in the sender (`crates/chv-stord-core/src/migration/sender.rs`):
after the VM is paused it sends `FinalSync` and finalizes without re-reading
the bitmap. A concurrent write is not *silently* lost — the finalize digest
(`crates/chv-stord-core/src/migration/volume_digest.rs`) is computed over the
source after the pause, so a destination that missed a write fails
verification and the task ends Failed instead of Completed — but converging
dirty rounds under load and a post-pause sweep are unimplemented, so the mode
is not claimed. What was actually proven on a real host (positive path plus
fail-closed identity/interruption negatives) is recorded in
`docs/evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.6-migration.md`.

**Write canary (issue #394, Option A — fail fast).** Since #394's Option A
ruling, concurrent source writes are not merely caught late at the finalize
digest: the sender samples a write-canary fingerprint of the source's
backing store immediately before bulk copy
(`StorageBackend::write_canary_probe`) and re-checks it at every
dirty-round boundary and at the pre-pause gate. On a file-backed backend
(`WriteCanaryCapability::FileStat`) any stat change — mtime, ctime, or
size; every `write(2)` through any descriptor updates mtime/ctime, the
hypervisor's included — fails the migration immediately with a distinct
`source_modified_during_migration` `failed_precondition` error, *before*
the VM pause and *before* the finalize digest is computed (an empty
`finalize_volume_digest` distinguishes the early failure). Backends whose
backing store cannot be stat-observed (block devices, RADOS objects)
report `WriteCanaryCapability::Unavailable` and keep the pre-canary
behavior: fail-late at the digest. The canary is a latency-of-failure
optimization layered in front of the digest, not a correctness gate of
its own — the residual window between the pre-pause gate and the pause
completing remains covered by the post-pause whole-volume digest.

**Pause-first mode (issue #394, Option C — temporary mandatory gate, #656).**
`TriggerDiskMigrationRequest.pause_first` (threaded end-to-end: the
agent's `MigrateVmRequest`→`MigrationConfig.pause_first`, the BFF
vm-mutate migrate action's `pause_first` JSON field, the WebUI
migrate modal's mandatory checked pause-first control, and
`chvctl migrate start --pause-first` / `chvctl vm migrate
--pause-first`) moves the VM-pause handshake to **before any source
byte is read**: the task enters the `PAUSED_PRE_COPY` status phase
with `needs_vm_pause = true` — observable with zero bytes transferred
— and the sender blocks there until `ResumeDiskMigration{vm_paused:
true}`. The canary baseline is sampled *after* the pause, so the
covered window is exactly the quiesced transfer; the dirty rounds then
converge trivially on the quiesced source; the finalize digest
verifies instead of catching loss. A migration in this mode is
correct by construction for any write pattern, at the cost of
downtime equal to the full disk+memory transfer — the operator-facing
alternative to #394's "retry with the source quiesced" answer.

**Fail-closed until #394 is proven (#656).** The user-facing API no
longer defaults to the live path: the BFF vm-mutate handler and the
control-plane mutation service reject `pause_first=false` (and a
missing field) with `400 Bad Request` — "live/concurrent-write
migration is not supported until #394 is proven; set pause_first=true
(stop-the-world)" — before any lifecycle dispatch, and both chvctl
commands fail closed client-side before sending a request. The WebUI
modal defaults to pause-first, renders the control checked and
disabled, and always sends `true`. This is a temporary gate, not a
new capability claim: live migration returns when #394 is proven.
The stord wire protocol still accepts `pause_first=false` (the
default) for internal/older callers; the gate lives at the
user-facing surfaces.

The sender fails closed (`failed_precondition`, before connecting) if
the mode is requested without a task attached: an operator who asked
for the pause must never get a silent degradation to quiescent-assumed
semantics. **T=0 skew guard (#582)**: stord echoes the requested mode
in `TriggerDiskMigrationResponse.pause_first`, and the agent fails
the migration at trigger time when a pause-first request comes back
without the echo — a stord that predates the field drops the unknown
request field (proto3) and would silently run the default path. The
guard is one-directional: default-mode requests never require an
echo, so a skewed stord still serves them.

## Transport
- gRPC bidirectional streaming: `StorageMigrationService.StreamBlocks` over a single `MigrationMessage` stream (`proto/node/chv-stord-migration.proto`)
- The migration stream is served on **two** listeners (`crates/chv-stord-core/src/server.rs`):
  - an **mTLS TCP listener** bound to the operator-configured `migration.listen_addr`, with **mandatory client-certificate authentication** — the TLS config is built with `client_ca_root(...)` and no client-auth-optional mode, so the handshake fails unless the peer presents a certificate chaining to `migration.client_ca_path`
  - stord's **Unix socket** (plaintext, local-node only), shared with the control RPCs
- The sender only ever dials `https://` with its client identity: an `http://` endpoint is force-upgraded to `https://` before dialing, and a missing TLS config is a hard precondition failure naming the config keys — there is **no plaintext fallback** (`crates/chv-stord-core/src/migration/sender.rs`)
- Identity material is loaded and validated fail-closed at **startup**, not lazily: unreadable files, mismatched keypairs, empty/invalid CA bundles, and half-configured client or receiver field sets are startup errors (`crates/chv-stord-core/src/migration/tls_config.rs`)
- mTLS authenticates a **node certificate**, not a migration: it does not prove the control plane requested this particular volume/destination/size. Every inbound stream therefore also carries a short-lived control-plane authorization (issue #663, below), verified **before** any receiving volume is created
- Both serving paths accept messages up to **8 MiB** (`MAX_MIGRATION_MESSAGE_SIZE_BYTES`, `crates/chv-stord-core/src/migration/mod.rs`, applied in `crates/chv-stord-core/src/server.rs`): a `BlockChunk` carries a full 4 MiB block plus protobuf overhead and exceeds tonic's 4 MiB default decode limit

## Migration authorization (issue #663)

mTLS alone leaves a confused-deputy hole: any CA-certified peer could open
`StreamBlocks` and make a destination `create_receiving_volume` with a
peer-chosen id/size/format — i.e. arbitrary volume creation. The control plane
is the only authority for *which* migration should happen, so it mints one
short-lived, single-use token per attached volume and the source agent
forwards it to the destination stord.

### Token format and claims

Wire form (printable ASCII, TOML/JSON-safe, no base64 dependency):

```
v1.<hex(canonical-JSON-claims)>.<hex(HMAC-SHA256)>
```

Claims:

| Field | Meaning |
|---|---|
| `version` | token format version (`1`); unknown versions are rejected |
| `source_node` | source node id the CP dispatched the migration from |
| `destination_node` | destination node id; must equal the receiver's `migration.node_id` |
| `volume_id` | exact volume id the destination may create/receive |
| `size_bytes` | exact receiving-volume size |
| `issued_at_unix_ms` | mint time; future skew > 60 s is rejected |
| `expires_at_unix_ms` | expiry; an expired token is rejected |
| `nonce` | 128-bit random, consumed exactly once by the receiver |

The MAC is HMAC-SHA256 under a **dedicated migration-signing secret** — never
the user/JWT, enrollment, webhook, or TLS key. The signing key is derived
with a domain-separation label and the token is signed over a second
domain-separation label, so the same configured bytes cannot be replayed as
another protocol's MAC. Minimum secret length is 32 bytes. Verification uses
the `hmac` crate's constant-time comparison.

### Receiver policy and ordering

`StorageMigrationServiceImpl` applies this order and never reaches
`create_receiving_volume` unless every step passes:

1. Validate the peer-supplied `volume_id`/receiving path (existing trust-boundary checks) and the 16 TiB size ceiling.
2. Verify the token: structure/version, constant-time MAC, destination node, volume id, size, expiry, issue-time skew, and lifetime ≤ 15 minutes.
3. Reserve one in-flight slot and `size_bytes` against the per-node admission limits.
4. Consume the nonce in the replay cache (bounded by token expiry).

The admission reservation is an RAII guard held for the whole stream
lifetime and released on success, failure, and stream close. A replay is
rejected even when capacity is free; a rejected admission does not consume
the nonce (the token may be retried after capacity is released). Tokens are
transient dispatch data and are never persisted in operations rows,
migration records, or `correlation_id`.

The replay cache is **memory-only** and bounded by token TTL: it is not
persisted across a stord restart, and each entry is purged once its token
expires (lazily on the next admission). A restart therefore loses replay
history, but the 900 s maximum token lifetime bounds the exposure — a token
can never be replayed after it expires regardless of cache state.

A receiver that has authorized a peer but then sees no message closes the
stream after a 300 s idle timeout (`RECEIVER_IDLE_TIMEOUT`), releasing its
admission slot. The same idle bound covers the **pre-Init** first read: an
authenticated peer that opens the stream and then never sends `InitMigration`
cannot pin a connection (or leak a per-connection task) indefinitely.
Without that bound a stalled authorized peer could pin a slot until TCP
eventually gave up.

`source_node` is signed but is **not** compared against the TLS peer
certificate identity. It is defense-in-depth metadata only; the enforced
authorization boundary is the signed destination node, volume, size, expiry,
and single-use nonce. A stolen token is therefore usable by any
CA-certified peer until it expires or is consumed.

A receiver with no valid authorization material **fails closed**:
`DenyAll` rejects every inbound stream. `DisabledInsecure` is reachable only
with the explicit development-only `migration.allow_insecure_unauthenticated
= true` and is loudly logged at startup. The control plane likewise refuses
to dispatch a disk migration when attached volumes exist and no signing
secret is configured, unless its own insecure flag is explicitly set; even
then the source agent refuses the tokenless dispatch unless
`allow_insecure_migration_dispatch = true` in its own config, and the
destination stord must also be in insecure mode.

**Residual mixed-config edge (diskless VMs):** the control plane sets the
transient `allow_insecure_unauthenticated` dispatch marker whenever its own
development flag is on and no volume tokens were minted. A diskless VM mints
no tokens by construction (there is no destination volume to authorize), so
the marker is still set even though the receiver never needs a token. If the
source agent's `allow_insecure_migration_dispatch` is off — the production
default — it refuses that `MigrateVm` with `FAILED_PRECONDITION` before any
disk or memory work. This is a configuration edge, not a security bypass (no
receiving volume is created), but operators who enable the control-plane
development flag must also enable the agent gate on every source node, or
must not combine that flag with diskless VMs.

### Admission limits

Each destination stord bounds inbound migrations independently of the token:

- `migration.max_inflight_receiving` (default **16**)
- `migration.max_inflight_receiving_bytes` (default **64 TiB**, i.e. 70,368,744,177,664 bytes)

These are **per-destination-node aggregate** ceilings, not per-VM limits: the
count covers every concurrent receiving stream on the node, and the byte
budget is the sum of each stream's token-authorized `size_bytes`. The default
16 admits a VM with up to 16 attached volumes; the 64 TiB byte budget keeps a
single node from accepting more than 64 TiB of concurrently receiving volume
storage. Both are checked before volume creation and must be non-zero (zero
aborts startup rather than meaning "unlimited"). Over-limit streams get
`RESOURCE_EXHAUSTED` and create nothing; the token is not consumed, so the
source may retry after capacity is released.

The source stord `TriggerDiskMigration` handler awaits this initial
handshake for up to 10 s and returns the destination's status synchronously,
which is what lets the source agent's bounded retry act on a capacity
rejection. If the TLS/Init handshake or receiving-volume creation exceeds
that bound, the trigger reports the migration as started and any later
admission or authorization failure surfaces only through the asynchronous
migration task — no automatic retry in that case.

**Residual shape risk:** because the count is node-wide, one VM with 16
attached volumes consumes the entire default stream budget, and two
concurrent 8-volume VM migrations on the same destination exhaust it as
well. A rejected source retries only a bounded number of times (four
attempts); a long-lived backlog at the destination therefore fails the
migration with an actionable `RESOURCE_EXHAUSTED` after the retry budget
rather than waiting indefinitely. Size the two limits for the largest
*simultaneous* set of receiving volumes the node should accept, not for a
single VM.

## Protocol Phases

### Phase 1: Handshake

```
Source                          Destination
  │                                 │
  │  InitMigration(volume_meta)     │
  │────────────────────────────────►│
  │                                 │
  │  MigrationReady(dest_volume_id) │
  │◄────────────────────────────────│
```

- Source sends: `volume_id`, `size_bytes`, `block_size` (4 MiB), `format` (always `"raw"` today), `checksum_type` (always `"crc32"`), and the per-volume control-plane `authorization` token (`crates/chv-stord-core/src/migration/sender.rs`). A missing token is an error at the agent before the trigger, except in the explicit development-only triple-gated insecure mode; stord then rejects the stream unless the destination is also in that mode.
- The sender sends `InitMigration` **before** awaiting the stream response: the tonic client future resolves only when the server sends response headers, and the server sends them only after it has read the first message, authorized it, and created the receiving volume (`crates/chv-stord-core/src/migration/sender.rs`)
- Dest validates before creating anything (`crates/chv-stord-core/src/migration/service.rs`):
  - `size_bytes` ≤ 16 TiB (`MAX_MIGRATION_SIZE_BYTES`)
  - `volume_id` is a safe id and the receiving path (`runtime_dir/{volume_id}.img`) stays inside `runtime_dir` — path-traversal defense at the trust boundary
  - the control-plane authorization token is present, correctly signed, unexpired, unused, and names exactly this destination node, `volume_id`, and `size_bytes`; the stream fits the per-node in-flight count/byte limits (see *Migration authorization*)
- Dest creates the receiving volume via `create_receiving_volume` — an existing file is a **hard refusal, never a truncate** (`crates/chv-stord-backends/src/trait.rs`)
- Dest responds `MigrationReady{dest_volume_id}` (the same volume id), or the stream fails with an error

### Phase 2: Bulk Copy

```
Source                          Destination
  │                                 │
  │  BlockChunk(offset, data, crc)  │
  │────────────────────────────────►│  (sequential, full volume)
  │  BlockChunk(offset, data, crc)  │
  │────────────────────────────────►│
  │        ...                      │
  │                                 │
  │  Ack(last_seq, status)          │
  │◄────────────────────────────────│  (every 64 chunks)
```

- Source reads the volume sequentially in 4 MiB chunks (`DEFAULT_BLOCK_SIZE` = `DIRTY_TRACKING_BLOCK_SIZE`, so bitmap bits map 1:1 to migration chunks) and sends each as a `BlockChunk` with CRC32 of the data (`crates/chv-stord-core/src/migration/sender.rs`)
- Immediately before this phase, the sender samples the **write-canary baseline** — a stat fingerprint of the source's backing store (`write_canary_probe`) — which every later phase boundary re-checks (#394, Option A; see Claimed mode)
- Sparse handling: an all-zero block is sent with empty `data`, `is_sparse = true`, and `crc32 = 0`; the receiver writes zeros if payload bytes are present and skips the write when the payload is empty (the receiving volume is created zero-initialized) (`crates/chv-stord-core/src/migration/sender.rs`, `migration/receiver.rs`)
- The receiver rejects a chunk whose `offset + len` would write past the end of the receiving volume (`crates/chv-stord-core/src/migration/receiver.rs`)
- Flow control: send window of at most 128 unacknowledged chunks, interval acks every 64 chunks, 30 s ack-wait timeout (see Flow Control)
- There is deliberately **no drain at the end of this phase**: the receiver cannot know the bulk phase ended until it sees the next boundary message (`RoundStart` or `FinalSync`), which the sender only sends after bulk copy returns — a drain here could deadlock until the 30 s timeout whenever the chunk count is not a multiple of the ack interval (issue #391). Every chunk is instead awaited at the next observable boundary

### Phase 3: Dirty Sync (iterative)

```
Source                          Destination
  │                                 │
  │  RoundStart(round_num,          │
  │    dirty_block_count)           │
  │────────────────────────────────►│
  │                                 │
  │  BlockChunk(offset, data, crc)  │  (only dirty blocks)
  │────────────────────────────────►│
  │        ...                      │
  │                                 │
  │  RoundComplete(round_num,       │
  │    blocks_sent, bytes_sent)     │
  │────────────────────────────────►│
  │                                 │
  │  Ack(last_seq, ACK_OK)          │  (round ack = window flush)
  │◄────────────────────────────────│
```

- Each round starts with a **write-canary re-check** against the migration-start fingerprint (`write_canary_probe`; a stat change fails the migration with `source_modified_during_migration` before any further data moves — issue #394, Option A), then an **atomic snapshot-and-clear** of the dirty bitmap (`snapshot_and_clear_dirty_bitmap`), so no stord-visible write is lost between reading the bitmap and clearing it (`crates/chv-stord-core/src/migration/sender.rs`, `crates/chv-stord-backends/src/trait.rs`)
- The round's dirty blocks are bracketed by `RoundStart` / `RoundComplete`
- The receiver answers every `RoundComplete` with an `Ack` carrying its cumulative sequence number — by stream ordering that includes every chunk of the round, so the round ack doubles as the ack-window flush; the sender drains after it until its last acknowledged sequence equals the last sequence it sent (`crates/chv-stord-core/src/migration/receiver.rs`, `migration/sender.rs`, issue #391)
- Round termination (`crates/chv-stord-core/src/migration/sender.rs`):
  - `dirty_block_count == 0` → exit immediately (the quiescent-volume common case)
  - `dirty_block_count < DIRTY_THRESHOLD` (1024 blocks = 4 GiB at 4 MiB) → exit
  - `MAX_DIRTY_ROUNDS` (10) reached → forced exit
- Progress (convergence round, dirty blocks remaining, bytes transferred) is published in the migration task state and served via `GetDiskMigrationStatus` (`crates/chv-stord-core/src/migration/task.rs`, `crates/chv-stord-core/src/handlers.rs`)

### Phase 4: VM Pause Handshake

```
Source stord                Agent                   Destination
  │                           │                         │
  │ needs_vm_pause = true     │                         │
  │ (task reaches             │                         │
  │  PausedFinalSync; sender  │                         │
  │  blocks on the pause      │                         │
  │  channel)                 │                         │
  │──────────────────────────►│  pause VM via the       │
  │                           │  Cloud Hypervisor API   │
  │                           │                         │
  │  ResumeDiskMigration(vm_paused=true)                │
  │◄──────────────────────────│                         │
  │                           │                         │
  │  FinalSync(vm_paused=true)│                         │
  │─────────────────────────────────────────────────────►│
```

- When the dirty rounds are done, the sender runs the **pre-pause gate** — the last write-canary re-check (#394, Option A); failing there means the VM was never paused, so no resume is needed — then the task moves to `PausedFinalSync` and sets `needs_vm_pause = true`, and the sender blocks on the task's pause channel (`crates/chv-stord-core/src/migration/sender.rs`, `migration/task.rs`)
- In pause-first mode (#394, Option C) this same handshake runs **before bulk copy** (`PausedPreCopy`): the pre-pause gate and the wait below it are then already satisfied — the VM has been paused since before the first source read — so the task transitions to `PausedFinalSync` for observability and the sender proceeds to `FinalSync` without waiting
- The agent (polling `GetDiskMigrationStatus`) pauses the VM via the Cloud Hypervisor API and signals back with `ResumeDiskMigration{vm_paused: true}` (`crates/chv-stord-core/src/handlers.rs`, `crates/chv-agent-core/src/migration.rs`)
- Only then does the sender emit `FinalSync{vm_paused: true}`
- There is **no post-pause dirty sweep** (issue #394): the last dirty round ran before the pause; for a quiescent volume there is nothing left to flush
- The receiver flushes its ack window at the `FinalSync` boundary, and the sender drains until every chunk is acknowledged before announcing finalization (fail-closed)

### Phase 5: Finalize

```
Source                          Destination
  │                                 │
  │  FinalizeComplete(total_bytes,  │
  │    total_chunks,                │
  │    volume_checksum)             │
  │────────────────────────────────►│
  │                                 │  re-compute digest over the
  │                                 │  destination volume
  │  FinalizeAck(verified, error)   │
  │◄────────────────────────────────│
```

- The sender computes a **versioned full-volume SHA-256 digest** over the source — after the pause — streamed through the same `read_block` path used for bulk copy (the volume is never held in memory) and carries it in `FinalizeComplete.volume_checksum` (`crates/chv-stord-core/src/migration/volume_digest.rs`, `migration/sender.rs`)
- Wire format: `"sha256:"` (7 ASCII bytes) followed by 32 raw digest bytes. The digest is self-describing and versioned so a future algorithm change is *detected*, never misinterpreted
- The receiver flushes any still-unacknowledged chunks (defense in depth; `FinalSync` normally already did), then re-computes the same digest over the destination and answers `FinalizeAck{verified, error_message}` (`crates/chv-stord-core/src/migration/receiver.rs`)
- **Fail-closed**: `verified = false` — digest mismatch, unknown/unparseable digest format, or an unreadable destination — makes the sender fail the migration with `Status::data_loss` and the task end Failed. `Completed` genuinely means "destination verified" (issue #392)
- Boundary acks still in flight when `FinalizeAck` is awaited are processed normally; a CRC-mismatch Ack arriving there still fails the migration
- **Bounded wait (#656)**: each read of the `FinalizeAck` wait is wrapped in a configurable timeout (default 30 s, production bounds 5–300 s; `MigrationSender::with_finalize_ack_timeout` for tests). On expiry the sender emits the migration error metric (`reason="finalize_ack_timeout"`), marks the task Failed with the timeout message, and returns `Status::deadline_exceeded("timed out waiting for FinalizeAck after Ns")`. A destination that never answers finalization can no longer hang the task — or leave the VM paused — forever.

## Dirty Block Tracking

**Mechanism:** a userspace bitmap maintained by the storage backend itself
(`enable_dirty_tracking`, `snapshot_and_clear_dirty_bitmap`,
`crates/chv-stord-backends/src/trait.rs`). There is no device-mapper snapshot
and no I/O interception.

**Bitmap spec:**
- 1 bit per block; the block size is `DIRTY_TRACKING_BLOCK_SIZE` (4 MiB, `crates/chv-stord-backends/src/trait.rs`) and must equal the migration chunk size so bits map 1:1 to chunks
- Bitmap is local to the source stord (not transferred)
- The snapshot-and-clear at each round start is atomic
- Bits are set only by stord's own `write_block`, whose only product caller is the migration receiver — **guest-initiated writes through the Cloud Hypervisor-held file descriptor and host-side writes to the volume file are not observed** (issue #394; see *Claimed mode / not claimed*)
- stord enables dirty tracking when a volume is opened and again before spawning the migration sender, so the first round can always snapshot a bitmap (`crates/chv-stord-core/src/handlers.rs`)

## Block Chunk Message

```protobuf
message BlockChunk {
  uint64 offset = 1;          // byte offset in volume
  bytes data = 2;             // block data (up to block_size bytes)
  uint32 crc32 = 3;           // CRC32 of data field
  bool is_sparse = 4;         // if true, data is empty, block is all zeros
  uint32 sequence_num = 5;    // monotonically increasing per stream
}
```

## Flow Control

- The sender maintains a send window of at most **128** unacknowledged chunks (`SendWindow`, `crates/chv-stord-core/src/migration/flow_control.rs`); when the window is full it blocks until an Ack arrives
- The receiver sends an `Ack` every **64** chunks while streaming (`DEFAULT_ACK_INTERVAL`, `crates/chv-stord-core/src/migration/receiver.rs`), and additionally at stream boundaries so the sender's per-phase drains complete for *arbitrary* chunk counts (issue #391):
  - every `RoundComplete` is answered with an `Ack` (the round acknowledgment, doubling as the window flush)
  - `FinalSync` and `FinalizeComplete` flush any chunks not yet acknowledged
- If no Ack arrives within **30 s**, the sender fails with `deadline_exceeded` and the task ends Failed — it does not pause and retry (`crates/chv-stord-core/src/migration/flow_control.rs`, `migration/sender.rs`)
- The `Backpressure` message exists in the proto and the sender honors one if it arrives — `handle_inbound_message` records the factor (`crates/chv-stord-core/src/migration/sender.rs`) and the `bulk_copy` / `dirty_sync_rounds` send loops apply the throttle sleep — but the receiver never sends it in the current implementation — it is a defensive wire surface, not an active mechanism

## Integrity

- Every `BlockChunk` carries CRC32 of the data field (0 for sparse chunks); the receiver verifies it on receipt (`crates/chv-stord-core/src/migration/receiver.rs`)
- A CRC mismatch is **fail-closed, not repaired**: the receiver answers `Ack{ACK_CRC_MISMATCH}` and fails the stream; the sender treats that Ack as `data_loss` and fails the migration. There is no NACK/retransmit protocol (`crates/chv-stord-core/src/migration/receiver.rs`, `migration/sender.rs`)
- At finalize the sender always carries the versioned full-volume SHA-256 digest (no size cutoff, no per-round checksums), and `verified = false` fails the migration with `data_loss` (issue #392) — per-chunk CRC32 catches corruption *in flight*, the digest catches corruption of the *assembled* volume

## Resumability and restart recovery

**There is no stream or chunk/bitmap resumption**, by design: a retried
migration is a fresh full protocol pass ending in finalize digest verification.
What #1057 adds is a durable metadata journal under
`<runtime_dir>/migrations/` (source records `source-<migration_id>.json`,
destination records `destination-<volume_id>.json`) written with an atomic
short target-independent temp sibling + `sync_all` + rename + directory sync
and an explicit schema version. Journal ids are validated against the actual
record filename length before any filesystem call — including before the
destination pre-stat/canonicalize and at the gRPC boundary (clean
`invalid_argument`, never `ENAMETOOLONG`; `create_destination_intent`
journal-id validation errors also map to `invalid_argument`). Records hold
role, peer/volume/handle identity, phase,
dirty-round/bitmap progress, bytes/digest, destination ownership state, and a
monotonically increasing generation; they never contain volume bytes or
authorization tokens. A missing journal directory is the normal
fresh/pre-journal state; an existing journal directory must be a real
directory (symlink/non-directory refused) and its `0700` mode is enforced
(failure to establish it is fatal). Only regular `*.json` entries participate:
interrupted `.tmp` siblings, non-`.json` files, and non-UTF-8 filenames are
ignored as strays. A `*.json` entry that is a symlink/non-regular file,
corrupt, misnamed (filename does not match its embedded id), ambiguous, or
has an unsupported schema version is a hard startup error rather than
silently dropped recovery ownership. Journal write failures are surfaced, not
ignored: failure to persist the initial trigger checkpoint refuses the
migration; a failed sender checkpoint fails the migration; failure to persist
`Receiving` aborts and cleans up the attempt; failure to persist `Finalized`
aborts before sending the verified ack and cleans up; a failed terminal
source-failure write leaves the last durable checkpoint, which restart
recovery converts from active to `Failed`; failed cleanup/removal is logged
and idempotent recovery retries it (including a failed removal of the
initial trigger record after its checkpoint write failed). Terminal source records (`Completed`/
`Failed`) are retained (not automatically pruned) so a post-restart status
poll still reports the outcome; this is a known journal-growth residual (an
operator may remove an old terminal record once its status is no longer
needed).

- **Source stord restart mid-transfer**: startup converts every active
  pre-restart source record to terminal `Failed` with a restart explanation
  (`needs_vm_pause = false`), persists the next generation, and rehydrates it
  into the task table. `GetDiskMigrationStatus` therefore reports `Failed`
  immediately; the agent poll resumes the paused source VM without waiting for
  the control-plane reaper (terminal records rehydrate as-is so a post-restart
  status poll still reports the recorded outcome). A restarted source does not
  pretend a sender is still alive and does not duplicate transfer work.
- **Destination stord restart mid-receive**: the destination record is
  written as `Preparing` before `create_receiving_volume` and advanced to
  `Receiving` only after creation succeeds. On startup, a `Receiving` record
  (stord provably created the carrier) or `Preparing` record whose pre-create
  artifact stat proved absence (`preexisting_artifact = Some(false)`) has its
  partial volume destroyed idempotently and its record removed. `Some(true)`
  (a pre-existing artifact) is never destroyed. For local-class records the
  persisted locator must be exactly `{volume_id}.img`, canonically contained
  under `runtime_dir`, and a regular file if present; absolute, `..`,
  unexpected, or symlink-escaping locators fail closed before `destroy`.
  `Finalized` (verified digest persisted before the verified `FinalizeAck`)
  keeps the volume; the record is removed only after the verified
  `FinalizeAck` is queued, so a crash before removal leaves a `Finalized`
  record that recovery clears while keeping the volume, and a crash after
  removal leaves no record while the volume stays. `Retained` (an explicit
  CRC/out-of-bounds/finalize-digest fail-closed failure deliberately kept for
  inspection) keeps both volume and record. An in-doubt `Preparing` intent
  (`preexisting_artifact = None`, e.g. a backend with no artifact stat or a
  create-failure race), or a backend whose `destroy` refuses loudly
  (Ceph/iSCSI), fails startup closed with the record retained and names the
  manual cleanup step.
  When a create failure must downgrade `Preparing(Some(false))` to the
  ambiguous `preexisting_artifact = None` shape and that persistence fails,
  the stale destructive record is neutralized by removal, or (if removal
  fails) quarantined by renaming out of the `*.json` recovery set to a
  non-`.json` `.migration-quarantine-*.stale` stray, with a severe outcome
  surfaced. If persistence, removal, and quarantine all fail, the stream
  fails closed with `DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE` naming the
  artifact/journal record that must be resolved before restarting stord.
- **Transport/premature stream abort**: the destination receiver closes the
  stream and destroys the stord-owned partial receiving volume and journal
  record, so a killed source does not leave an orphan. Explicit
  integrity/protocol rejections (CRC mismatch, out-of-bounds chunk, non-verified
  finalize digest) retain the partial for operator inspection and persist the
  `Retained` phase so restart does not erase that evidence; the pre-existing
  retry refusal (`create_new` / pre-create stat) remains the guard against
  silently truncating it. Ordering is explicit: `Retained` is persisted (or
  the stale active record is removed) **before** the receiver sends the
  explicit rejection response (`Ack{ACK_CRC_MISMATCH}` or
  `FinalizeAck{verified:false}`), and out-of-bounds chunks likewise persist
  `Retained` (or remove the stale record) before the receiver stream fails
  (out-of-bounds sends no Ack). A crash immediately after the peer observes a
  rejection therefore cannot make restart recovery delete the retained
  partial. If a rejection channel closes after retention, the receiver still
  keeps the retained (cleanup-off) outcome. `Retained` persistence is attempted
  with bounded retries; if the write still fails, the receiver removes the
  stale `Receiving` record as a fail-closed fallback so restart recovery will
  not destroy the retained partial, surfaces a severe outcome (and appends it
  to the rejection `FinalizeAck` error message when one is being sent) without
  claiming retention was persisted, and loses durable `Retained` metadata; if
  that removal also fails, the severe outcome explicitly states restart
  recovery may delete the partial and the operator must preserve it before
  restarting.
- **Operator recovery for retained/ambiguous/unsupported records**: inspect the
  named journal record and destination artifact, remove them manually once
  verified safe, then re-trigger; the new run is a full protocol pass. The
  CP-side view (reaper, rollback, source-VM resume) is specified in
  `live-migration-spec.md`. Local detached snapshot/clone/restore/delete
  resolution after restart is covered in `docs/OPERATIONS.md` (#1003/#1057);
  non-local or unknown classes retain the #376 cross-restart caveat.

## Error Handling

| Error | Source Action | Dest Action |
|---|---|---|
| Stream disconnect / premature close | Task Failed (transport error or 30 s ack timeout) | Releases its backend handle, destroys the stord-owned partial receiving volume and journal record (no orphan) |
| Explicit integrity/protocol rejection (CRC mismatch, out-of-bounds chunk, non-verified finalize) | Fails (fail-closed) | Persists `Retained` (bounded retries; if the write still fails, removes the stale `Receiving` record and surfaces a severe outcome without claiming retention persisted) BEFORE sending any rejection response (out-of-bounds sends no Ack and persists before failing the stream); releases its backend handle and keeps the partial receiving volume for operator inspection |
| CRC mismatch | Fails with `data_loss` | Persists `Retained` (or removes the stale active record) before sending `Ack{ACK_CRC_MISMATCH}`, then fails/retains the stream |
| Write error at dest | Fails (stream error) | Fails the stream with an internal error |
| Receiving volume creation fails (incl. existing pre-existing file) | Handshake fails | Existing artifact is refused before any intent/create (`create_new`, never truncate); a post-create failure removes stord's own half-created carrier, while an externally appeared or unobservable artifact downgrades the journal intent to fail-closed ambiguous state; if that downgrade write fails, the stale `Preparing(Some(false))` record is removed/quarantined with a severe outcome (fail-closed precondition if neutralization also fails) |
| Chunk past end of receiving volume | — | Persists `Retained` (or removes the stale active record) before failing with `invalid_argument`; no Ack is sent and the partial is kept |
| Timeout (no Ack in 30 s) | `deadline_exceeded`, task Failed | — |
| Timeout waiting for `FinalizeAck` (default 30 s, #656) | `deadline_exceeded`, task Failed | — |
| Live (`pause_first=false`) request at the user-facing API (BFF/chvctl/UI, #656) | `400 Bad Request` before dispatch (CLI fails locally) | — |
| Finalize digest mismatch / unknown format / unreadable destination | `data_loss`, task Failed | Persists `Retained` (or removes the stale active record) before sending `FinalizeAck{verified: false}` with a content-free error message (plus severe retention warning if retention metadata could not be persisted) |
| Oversized InitMigration (> 16 TiB), unsafe volume_id, or destination journal filename > 255 bytes | Handshake fails before pre-stat/journal/artifact side effects | `invalid_argument` (clean validation, never `ENAMETOOLONG` I/O) |
| Missing migration authorization | Handshake fails before volume creation | `unauthenticated` |
| Malformed/expired/not-yet-valid/bad-signature/wrong-destination/wrong-volume/wrong-size/replayed token | Handshake fails before volume creation | `permission_denied` |
| Receiver has no authorization verifier configured (`DenyAll`) | Handshake fails before volume creation | `failed_precondition` |
| In-flight count or byte limit exceeded | Handshake fails before volume creation | `resource_exhausted` |

Note: `ACK_WRITE_ERROR` is defined in the proto but never emitted by the
current receiver — destination write failures surface as stream errors
instead.

## Proto Service Definition

```protobuf
service StorageMigrationService {
  // Bidirectional streaming for block transfer
  rpc StreamBlocks(stream MigrationMessage) returns (stream MigrationMessage);
}

message MigrationMessage {
  oneof payload {
    InitMigration init = 1;
    MigrationReady ready = 2;
    BlockChunk chunk = 3;
    Ack ack = 4;
    Backpressure backpressure = 5;
    RoundStart round_start = 6;
    RoundComplete round_complete = 7;
    FinalSync final_sync = 8;
    FinalizeComplete finalize_complete = 9;
    FinalizeAck finalize_ack = 10;
    MigrationError error = 11;
  }
}

message InitMigration {
  string volume_id = 1;
  uint64 size_bytes = 2;
  uint32 block_size = 3;
  string format = 4;           // "raw" or "qcow2"
  string checksum_type = 5;    // "crc32"
  string authorization = 6;    // short-lived CP migration token (issue #663)
}

message MigrationReady {
  string dest_volume_id = 1;
}

message Ack {
  uint64 last_offset = 1;
  uint32 last_sequence_num = 2;
  AckStatus status = 3;
}

enum AckStatus {
  ACK_OK = 0;
  ACK_CRC_MISMATCH = 1;
  ACK_WRITE_ERROR = 2;
}

message Backpressure {
  float slow_down_factor = 1;  // 0.5 = halve send rate
}

message RoundStart {
  uint32 round_num = 1;
  uint64 dirty_block_count = 2;
}

message RoundComplete {
  uint32 round_num = 1;
  uint64 blocks_sent = 2;
  uint64 bytes_sent = 3;
}

message FinalSync {
  bool vm_paused = 1;
}

message FinalizeComplete {
  uint64 total_bytes = 1;
  uint64 total_chunks = 2;
  // Versioned, self-describing full-volume digest the receiver must
  // re-compute over the destination before reporting verified=true:
  // "sha256:" (7 ASCII bytes) followed by 32 raw digest bytes. Receivers
  // fail closed on unrecognized formats. (Previously optional/unused.)
  bytes volume_checksum = 3;
}

message FinalizeAck {
  bool verified = 1;
  string error_message = 2;   // populated if verified=false
}

message MigrationError {
  MigrationErrorCode code = 1;
  string message = 2;
}

enum MigrationErrorCode {
  MIGRATION_ERROR_UNSPECIFIED = 0;
  MIGRATION_ERROR_DISK_FULL = 1;
  MIGRATION_ERROR_IO_ERROR = 2;
  MIGRATION_ERROR_VOLUME_NOT_FOUND = 3;
  MIGRATION_ERROR_CHECKSUM_MISMATCH = 4;
  MIGRATION_ERROR_TIMEOUT = 5;
}
```

(`proto/node/chv-stord-migration.proto` is the source of truth; the sender
never emits `MigrationError` today — both peers handle it defensively.)

## Configuration

The operator-facing config surface is the stord `[migration]` section
(`StordMigrationConfig`, `crates/chv-config/src/lib.rs`), plus the stord-level
`migration_dest_allowlist` and the control-plane `[migration]` section
(`ControlPlaneMigrationConfig`). Authorization and admission are
configurable; flow-control internals (`ack_interval`, `send_window`,
timeouts, block size) remain constants — see below.

### `[migration]` (stord config, `crates/chv-config/src/lib.rs`)

`migration.enabled` is the single master switch for both halves of migration
TLS. All validation is fail-closed at startup
(`crates/chv-stord-core/src/migration/tls_config.rs`,
`cmd/chv-stord/src/main.rs`).

| Parameter | Required when | Description |
|---|---|---|
| migration.enabled | — | Master switch. `false` (default): no migration credentials, migration actions unavailable. `true`: at least one half (client and/or receiver) must be configured |
| migration.client_cert_path | any client field set | PEM node/client certificate (issued by the CHV CA) the sender presents to the destination |
| migration.client_key_path | any client field set | PEM private key for the client certificate |
| migration.ca_cert_path | any client field set | PEM CA bundle used to validate the migration destination |
| migration.dest_server_name | any client field set | Expected server name in the destination's certificate (DNS SAN / identity) |
| migration.listen_addr | any receiver field set | TCP address for the migration receiver mTLS listener, e.g. `"0.0.0.0:50052"`. Unset (default) = source-only stord, no inbound migrations |
| migration.server_cert_path | any receiver field set | PEM server certificate presented to migration peers |
| migration.server_key_path | any receiver field set | PEM private key for the server certificate |
| migration.client_ca_path | any receiver field set | PEM CA bundle used to authenticate peer client certificates on the receiver listener (client-cert auth is mandatory) |
| migration.node_id | receiver enabled and authorization not explicitly disabled | This stord's node id; the token's `destination_node` claim must match it. Must equal the owning agent's node id |
| migration.signing_secret | alternative to `signing_secret_file` | Dedicated migration HMAC secret (≥ 32 bytes). Prefer the file form; never the JWT/enrollment secret. Never logged |
| migration.signing_secret_file | required for a receiver unless `signing_secret`/`CHV_MIGRATION_SIGNING_SECRET` is set | File containing the dedicated migration-signing secret (trimmed). Mutually exclusive with `signing_secret`; root:chv 0640 |
| migration.allow_insecure_unauthenticated | development only | Explicit bypass: inbound streams need no token. Default false = fail closed. Requires the control plane's matching flag and the source agent's `allow_insecure_migration_dispatch`; logged loudly |
| migration.max_inflight_receiving | no (default 16) | Per-destination-node aggregate maximum concurrent inbound receiving migrations. Zero aborts startup |
| migration.max_inflight_receiving_bytes | no (default 64 TiB / 70,368,744,177,664 bytes) | Per-destination-node aggregate maximum total bytes reserved by concurrent inbound receiving migrations. Zero aborts startup |

The `CHV_MIGRATION_SIGNING_SECRET` environment variable is the last-resort
fallback when neither config key is set. It is shared with the control-plane
process on nodes that run both, and must still be a dedicated secret.

Fail-closed gating rules (issues #390, #395, #401, #663):

- `enabled = false` with **any** client identity field (`client_cert_path`, `client_key_path`, `ca_cert_path`, `dest_server_name`) set → startup error
- `enabled = false` with **any** receiver TLS field (`listen_addr`, `server_cert_path`, `server_key_path`, `client_ca_path`) set → startup error (an operator who believes migration is off must not get an inbound TCP listener). Authorization/admission keys (`node_id`, `signing_secret*`, `max_inflight_*`, `allow_insecure_unauthenticated`) are not TLS-listener fields: they never configure the listener and remain inert for it while `enabled = false`. They are still loaded and enforced by the always-present UDS migration service, so the authorization/admission policy applies to `StreamBlocks` on the local socket regardless of `enabled`
- `enabled = true` with **no** client fields → destination-only stord: no client identity, outbound migration actions fail with a `failed_precondition` error (issue #401). The client half is all-or-nothing *when any client field is set*. The receiver half is all-or-nothing *when any receiver field is set*; `enabled = true` with **no** receiver fields is a legitimate source-only stord (no listener, logged at startup)
- `enabled = true` with **neither** half configured → startup error (an enabled migration section that configures nothing is a misconfiguration)
- Receiver files unreadable, keypair mismatch, empty/invalid CA bundle, or an unparseable `listen_addr` → startup error
- A configured receiver with no signing secret/node id → startup error. The only bypass is the explicit `allow_insecure_unauthenticated = true`; there is no silent downgrade
- A signing secret shorter than 32 bytes, empty, or configured through both `signing_secret` and `signing_secret_file` → startup error
- Admission limits of zero → startup error (they are never interpreted as "unlimited")

Stord additionally enforces `migration_dest_allowlist` (top-level stord key,
not under `[migration]`): the destination endpoint host of every
`TriggerDiskMigration` must be listed (empty list = allow all)
(`crates/chv-stord-core/src/handlers.rs`).

### Hardcoded protocol constants (not config)

| Constant | Value | Where |
|---|---|---|
| Migration block size | 4 MiB (`DEFAULT_BLOCK_SIZE` = `DIRTY_TRACKING_BLOCK_SIZE`; must equal the bitmap's per-bit block) | `crates/chv-stord-core/src/migration/sender.rs`, `crates/chv-stord-backends/src/trait.rs` |
| Dirty convergence threshold (`DIRTY_THRESHOLD`) | 1024 blocks | `crates/chv-stord-core/src/migration/sender.rs` |
| Max dirty rounds (`MAX_DIRTY_ROUNDS`) | 10 | `crates/chv-stord-core/src/migration/sender.rs` |
| Ack interval (`DEFAULT_ACK_INTERVAL`) | 64 chunks | `crates/chv-stord-core/src/migration/receiver.rs` |
| Send window (max unacked) | 128 chunks | `crates/chv-stord-core/src/migration/flow_control.rs` |
| Ack-wait timeout | 30 s | `crates/chv-stord-core/src/migration/flow_control.rs` |
| Max gRPC message size (`MAX_MIGRATION_MESSAGE_SIZE_BYTES`) | 8 MiB (2 × block size; a `BlockChunk` carries a full 4 MiB block plus protobuf overhead, exceeding tonic's 4 MiB default) | `crates/chv-stord-core/src/migration/mod.rs` |
| Max migrated volume size (`MAX_MIGRATION_SIZE_BYTES`) | 16 TiB | `crates/chv-stord-core/src/migration/service.rs` |
| Default migration-token TTL (`DEFAULT_MIGRATION_TOKEN_TTL`) | 300 s (CP-configurable via `migration.token_ttl_seconds`) | `crates/chv-common/src/migration_auth.rs` |
| Max accepted token lifetime (`MAX_MIGRATION_TOKEN_TTL`) | 900 s; longer tokens are rejected even with a valid MAC | `crates/chv-common/src/migration_auth.rs` |
| Migration-token clock skew (`MIGRATION_TOKEN_CLOCK_SKEW`) | 60 s on `issued_at` | `crates/chv-common/src/migration_auth.rs` |
| Minimum migration-signing secret (`MIN_MIGRATION_SIGNING_SECRET_BYTES`) | 32 bytes | `crates/chv-common/src/migration_auth.rs` |
| Migration TLS handshake timeout (`MIGRATION_HANDSHAKE_TIMEOUT`) | 30 s (how long an accepted connection may take to complete its TLS handshake before the migration receiver gives up on it and closes it; guards only the ClientHello-never-arrives case — deliberately not a tunable) | `crates/chv-stord-core/src/server.rs` |

## Non-goals
- Compression (may add later if network is bottleneck)
- Encryption beyond mTLS (data is encrypted in transit by TLS)
- Multi-volume parallel streams (one stream per volume in v1)
- Bandwidth throttling via the wire (`Backpressure` is never sent by the receiver; use OS-level tc/qdisc if needed)
- Retransmission of failed chunks (fail-closed instead — see Integrity)
- Stream/chunk/bitmap resumption of interrupted transfers (see Resumability and restart recovery; #1057 provides fast-fail + cleanup only)
- Concurrent-write ("live") disk migration — not claimed; see *Claimed mode / not claimed* (issue #394)

## Security requirements
- mTLS is mandatory and total: the sender refuses to run without `MigrationTlsConfig` (no plaintext fallback, `http://` endpoints are force-upgraded before dialing), and the receiver listener requires client-certificate authentication (`crates/chv-stord-core/src/migration/sender.rs`, `crates/chv-stord-core/src/server.rs`)
- Identity material is validated at startup — fail-closed, never a skipped-verify option (`crates/chv-stord-core/src/migration/tls_config.rs`)
- The sender validates the destination against the configured CA bundle and expected server name (`migration.ca_cert_path`, `migration.dest_server_name`)
- Destination endpoints are constrained by `migration_dest_allowlist` (`crates/chv-stord-core/src/handlers.rs`)
- Volume data never written to intermediate storage (direct stream between peers); the receiving volume path is contained inside the destination's `runtime_dir` with unsafe ids rejected (`crates/chv-stord-core/src/migration/service.rs`)
- Fail-closed validation never truncates an existing destination carrier (`create_new` + pre-create artifact stat). Transport/premature aborts and stord restart recovery destroy only a provably stord-owned partial receiving volume; local-class persisted locators must be exactly `{volume_id}.img` and canonically contained under `runtime_dir` before `destroy` (absolute/`..`/unexpected/symlink-escaping locators fail closed); explicit CRC/out-of-bounds/finalize-digest rejections persist `Retained` (or fail-closed remove the stale `Receiving` record and surface severe failure if persistence is impossible) before sending their rejection response and keep the partial for operator inspection, and ambiguous/non-local-unsupported cleanup fails closed with the journal record retained — removal is the documented operator step

## Recovery model
- Stream break at any phase: the source task ends Failed (no stream resume); destination transport/premature abort destroys its stord-owned partial, while explicit integrity/protocol failures durably retain it as `Retained` (or remove the stale `Receiving` record and surface severe failure if `Retained` persistence is impossible) BEFORE the rejection Ack/FinalizeAck is sent
- Source stord restart mid-transfer: durable source records recover as terminal `Failed` immediately (restart message, `needs_vm_pause = false`) so status polling resumes the source VM; a retry starts a fresh transfer; terminal source records are retained rather than auto-pruned (known journal-growth residual)
- Destination stord restart mid-transfer: durable destination records recover idempotently — destroy provably stord-created `Preparing(Some(false))`/`Receiving` partials after validating local locator canonical containment, keep `Finalized`/pre-existing/`Retained` (with `Finalized` record removal after the verified ack is queued), fail closed on ambiguous, invalid-locator, or unsupported-cleanup records; a failed ambiguous-downgrade persist removes or quarantines the stale `Preparing(Some(false))` record (or fails closed with `DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE` if neutralization also fails)
- Regular `.json` journal entries that are symlink/non-regular, corrupt, misnamed, or unsupported-version fail stord startup loudly; non-`.json`/non-UTF-8 stray files (including `.migration-quarantine-*.stale`) and `.tmp` siblings are ignored; journal writes/removals are atomic/versioned and write failures are surfaced (initial/checkpoint failure fails the migration and a failed initial-record cleanup is logged, terminal failure leaves the last durable checkpoint for restart recovery, and `0700` setup failure is fatal); absent journal dir is empty state
- Documented operator recovery for `Retained`, ambiguous, invalid-locator, or unsupported-cleanup records: remove the named partial destination volume and journal record, re-trigger — the new run is a full protocol pass ending in digest verification
- Snapshot-handle boundary after restart: detached local carriers resolve canonically (#1003/#1057); non-local/unknown classes keep the #376 caveat
- The CP-side view (reaper, rollback, source-VM resume) is specified in `live-migration-spec.md`

## Implementation Status

| Protocol element | File | Status |
|---|---|---|
| Phase 1: Handshake (InitMigration/MigrationReady) | sender.rs, service.rs | DONE — init-before-stream ordering, 16 TiB cap, receiving-path traversal defense, create_new refusal on existing files |
| Phase 2: Bulk copy (sequential 4 MiB streaming) | sender.rs `bulk_copy()` | DONE |
| Phase 2: CRC32 per chunk | sender.rs, receiver.rs | DONE |
| Phase 2: Sparse block detection | sender.rs `is_all_zeros()` | DONE — all-zero blocks sent as empty payload with crc32=0 |
| Phase 3: Dirty sync rounds | sender.rs `dirty_sync_rounds()` | DONE — atomic snapshot-and-clear per round, `RoundStart`/chunks/`RoundComplete`, `DIRTY_THRESHOLD`/`MAX_DIRTY_ROUNDS` constants, early exit at 0 dirty |
| Phase 3/4: Write canary | sender.rs `verify_source_canary()`, backends `write_canary_probe()` | DONE — file-stat fingerprint sampled before bulk copy, re-checked at every round boundary and the pre-pause gate; `source_modified_during_migration` fail-fast (issue #394, Option A) |
| Phase 3: Round acks / boundary flushes | receiver.rs, sender.rs | DONE — ack every 64 chunks, round ack on `RoundComplete`, window flush at `FinalSync`/pre-`FinalizeAck` (issue #391) |
| Phase 4: Pause handshake (`needs_vm_pause` → `ResumeDiskMigration{vm_paused:true}` → `FinalSync{vm_paused:true}`) | sender.rs, task.rs, handlers.rs | DONE — no post-pause dirty sweep (issue #394, see Claimed mode) |
| Phase 0/4: Pause-first mode (`pause_first` → `PAUSED_PRE_COPY` before bulk copy; fail-closed without a task) | sender.rs, handlers.rs, task.rs; agent migration.rs, daemon_clients.rs, agent_server.rs; CP bff_mutations.rs; BFF handlers/vms.rs; chvctl; WebUI | DONE — issue #394, Option C; mandatory at the user-facing API until #394 is proven (issue #656, see Claimed mode) |
| Phase 5: Finalize digest | volume_digest.rs, sender.rs | DONE — versioned SHA-256 over the full source, sent in `FinalizeComplete.volume_checksum` (issue #392) |
| Phase 5: Bounded `FinalizeAck` wait | sender.rs `finalize_ack_timeout` | DONE — 30 s default, 5–300 s production bounds; timeout marks task Failed and returns `deadline_exceeded` (issue #656) |
| Phase 5: Destination verification | receiver.rs `verify_destination()` | DONE — re-computes the digest over the destination; `verified=false` ⇒ sender fails with `Status::data_loss`, task Failed |
| Durable restart journal / fast-fail / ownership cleanup (#1057) | migration/journal.rs, task.rs, sender.rs, receiver.rs, service.rs, handlers.rs, server.rs | DONE — versioned atomic source/destination journal with symlink/non-regular rejection, 0700 enforcement, filename-bounded ids validated before side effects/short temp names, canonical local-locator validation; active source recover→Failed status (resume VM) with terminal record retention residual; rejection `Retained` persisted (or stale record removed) strictly before AckCrcMismatch/FinalizeAck verified=false; destination partial cleanup (`Preparing(Some(false))`/`Receiving`) with `Finalized`/`Retained`/pre-existing preservation, Retained-write fallback/severe outcome, ambiguous-downgrade remove/quarantine fail-closed, and fail-closed ambiguity/corruption; no stream resume |
| Flow control (SendWindow, Ack) | flow_control.rs | DONE — window 128, ack interval 64, 30 s timeout |
| gRPC message size limit (8 MiB, both serving paths) | migration/mod.rs, server.rs | DONE |
| mTLS on migration channel (client half) | sender.rs, tls_config.rs | DONE — sender refuses to run without `MigrationTlsConfig`; identity loaded and validated at startup |
| mTLS on migration channel (receiver half) | server.rs `serve_migration_tls`, tls_config.rs | DONE — TLS TCP listener with mandatory client-cert auth, all-or-nothing receiver fields (issue #390) |
| Backpressure handling | sender.rs `handle_inbound_message` | DONE (sender side) — the receiver never sends `Backpressure`; defensive surface only |

### Known constraints

1. **Durable restart recovery is fast-fail plus ownership cleanup, not stream
   resumption** — source records are rehydrated as terminal `Failed` (the agent
   poll resumes the source VM) and destination records prove/clean or fail
   closed; a retry is a fresh full transfer. One narrow commit-ack window
   remains by distributed-commit necessity: if the destination persists
   `Finalized` (verified digest committed) and crashes before the sender
   observes the verified `FinalizeAck`, restart recovery keeps the committed
   volume and clears the record while the source task fails; a retry then
   refuses to truncate the existing carrier and requires operator inspection
   (deleting the verified destination volume is deliberately not automatic).
   The `Finalized` record is removed only after the verified `FinalizeAck` is
   queued, so a crash either side of that removal leaves the same committed
   volume (record retained then cleared, or already absent). Explicit
   rejection retention is ordered before the rejection Ack/FinalizeAck, so a
   crash after the peer observes `AckCrcMismatch`/`FinalizeAck{verified:false}`
   cannot race a still-`Receiving` record into destructive cleanup; a crash
   before the response leaves the normal interrupted-`Receiving` cleanup path
   (the peer never observed a rejection). Regular `.json`
   journal entries that are symlink/non-regular, corrupt, misnamed, or
   unsupported-version fail stord startup loudly; non-`.json`/non-UTF-8 stray
   files and `.tmp` siblings are ignored; ambiguous ownership, failed
   ambiguous-downgrade neutralization (`DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE`),
   invalid local locators, and non-local backends that refuse `destroy` keep
   the record and require manual cleanup (see *Recovery model*). Terminal
   source records are retained rather than auto-pruned so post-restart status
   remains readable (known journal-growth residual). Journal-write failure
   semantics are explicit rather than silently durable: required
   trigger/checkpoint writes fail the migration closed (including logging a
   failed cleanup of the initial trigger record), a failed terminal
   source-failure write leaves the last active checkpoint for restart
   recovery, and a failed ambiguous create-failure downgrade removes or
   quarantines the stale destructive record before returning a severe error.

2. **Concurrent-write migration is not claimed** — see *Claimed mode / not
   claimed*; issue #394 is the durable record. The dirty bitmap only observes
   stord's own `write_block` (its only product caller is the migration
   receiver), and the sender performs no post-pause final sweep.

2. **Destination-only stord was not expressible (RESOLVED — issue #401)**:
   `migration.enabled = true` used to gate *both* halves, making the client
   identity mandatory even on a stord that only ever receives migrations, so
   only source-only was expressible. Recorded as a config-model finding in
   the M4.6 evidence doc (§4.2). Resolved in #401: under `enabled = true`
   the two halves are now independently optional (each all-or-nothing within
   itself; **neither** half configured is a startup error — see the config
   table and gating rules above), so destination-only is expressible by
   configuring the receiver half alone
   (`crates/chv-stord-core/src/migration/tls_config.rs`).

3. **mTLS rejection observability (RESOLVED — issue #402 / PR #479,
   further hardened in #485)**: identity rejections used to surface at the
   client as opaque, race-dependent transport-level errors, and the
   destination logged nothing about a rejected handshake — fail-closed
   held, but triage required reproducing the handshake out-of-band.
   Recorded as a handshake-observability finding in the M4.6 evidence doc
   (§4.3). Resolved in #479: the sender now walks the tonic connect
   error's source chain and surfaces the terminal rustls alert/reason
   (wrong CA, wrong server name, expired destination certificate are
   distinguishable) in the failure message and the migration task's
   `error_message`, and the destination completes the handshake in its
   own accept loop and warn-logs every rejected handshake with the peer
   address and the reason — including received fatal alerts, so a
   sender-aborted handshake is distinguishable from a
   receiver-initiated rejection. Hardened in #485: the fatal-alert leg
   is pinned by test, a peer that goes silent mid-handshake is closed by
   a 30 s handshake timeout (info line with the peer) instead of pinning
   the accept loop, and a handshake completing after a raced shutdown is
   debug-logged rather than silently dropped
   (`crates/chv-stord-core/src/migration/sender.rs`,
   `crates/chv-stord-core/src/server.rs`).

What was actually exercised on a real host — the positive two-stord mTLS
migration and every fail-closed identity/plaintext/interruption negative — is
recorded in
`docs/evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.6-migration.md`;
the dirty-round transfer-under-concurrent-writers boundary of that evidence
is exactly the not-claimed mode above.
