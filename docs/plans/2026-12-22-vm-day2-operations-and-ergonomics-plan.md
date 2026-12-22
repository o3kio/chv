# VM day-2 operations and ergonomics: critique and fix plan (WebUI + chvctl)

Prepared on 2026-12-22 against `origin/main` at `16edcdb4`. An implementing agent with a limited context window should execute this plan one work package (WP) at a time. Each WP lists the files it may read, the files it changes, the tests that prove the change, and when it is done. Do not rediscover the repository.

Every claim in §1–§2 cites the file and line it was verified against. If a cited line has moved, re-locate it with `rg -n`; do not guess.

---

## 1. Critique: what is wrong today

### 1.1 Problems the operator reported (all confirmed)

| # | Complaint | Root cause (verified) | Layer |
|---|---|---|---|
| P1 | **Header buttons do not change when the VM becomes Running** | (a) `ui/src/routes/vms/[id]/+page.ts:157-177` loads the detail once, using `cachedFetch('vms:detail:<id>', …, DETAIL_TTL)` (60 s). The page never polls. `AppShell.svelte:36-60` polls only the inventory, and `vm-detail-data.svelte.ts:32-97` refreshes only tab subresources, never the summary. (b) The task stream that should trigger a refresh after a task finishes only includes operations whose `requested_at` is less than 30 s old: `crates/chv-webui-bff/src/handlers/tasks.rs:411-430` (`WHERE requested_at > now - 30 seconds`). A start that takes longer than 30 s drops out of the stream before it finishes, so its terminal event never reaches the browser. While the stream is connected, `task-stream.svelte.ts:258` switches off the fallback polling. (c) `+page.svelte:71-85` clears `pendingAction` as soon as the request is accepted, not when the observed state changes. The buttons deliberately follow the **observed** state (`vm-detail-power.ts:104-124`), so they keep showing the old state until something re-fetches it. | UI + BFF |
| P2 | **Cannot edit the attached network, even when the VM is stopped** | Core (the default `core-managed` authority) refuses it: `crates/cellhv-core-operations/src/lib.rs:1750-1763` returns `AttachNetwork`/`DetachNetwork` → *"dynamic attach/detach is unsupported for Core M1"*. `UpdateVm` is compute-only and rejects any attachment-topology change (`lib.rs:1601-1642`). The control plane fails `add_net`/`remove_device` closed on core-managed nodes (`docs/specs/ops/legacy-authority-retirement.md` row 8). There is no BFF route, UI form or CLI verb for it. | Core + CP + BFF + UI + CLI |
| P3 | **Cannot add disks from the instance** | The backend already supports it. Core `AttachVolume` exists (`lib.rs:1674+`) and hot-plugs into a running VM, or stages the disk for a stopped one (`crates/chv-agent-runtime-ch/src/core_runtime.rs:1463-1591`). The BFF has `/v1/volumes/create` and `/v1/volumes/mutate` with attach/detach (`handlers/volumes.rs:806-879`). The only place to attach is the **volume** detail page (`ui/src/routes/volumes/[id]/+page.svelte:29-89`). The instance page has no Add disk / Attach / Detach, and `chvctl` has no attach or detach verb. | UI + CLI only |
| P4 | **Cannot resize a disk online** | Core-managed resize is limited to *detached*, local, raw data volumes, growth only (retirement row 16). The CP rejects `resize_disk` on core-managed nodes (row 9). The legacy agent `resize_disk` also **calls the wrong Cloud Hypervisor endpoint**: it uses `/api/v1/vm.resize-zone` (memory zone) instead of `/api/v1/vm.resize-disk` (`crates/chv-agent-runtime-ch/src/process.rs:10893-10908`; see `docs/specs/ops/cloud-hypervisor-reference.md:122-123`). | Core + CP + agent + stord + UI + CLI |
| P5 | **Header buttons are wide icon+label pills ("▶ Start", "⏻ Shutdown")** | `ui/src/lib/components/vms/VmDetailActions.svelte:86-171` renders Console, Start, Shutdown and Restart, each as a 13 px icon plus a label. Power Off, Migrate, Rename (disabled) and Delete sit behind "More". There is no Pause/Resume, even though Core pause/resume landed (retirement row 9) and BFF `mutate_vm` lists pause/resume in its power family (`handlers/vms.rs:2133`). | UI |

### 1.2 Other missing parts in the WebUI (ranked by operator impact)

1. **There is no hardware editor at all.** The "Configuration" tab is a read-only property grid (`VmDetailTabContent.svelte:101-117`). CPU/RAM resize of a stopped VM works in the backend and CLI (`/v1/vms/resize`; the UI client `ui/src/lib/bff/vms.ts:81` exists), but **no UI form calls it**.
2. **Rename is a permanently disabled "Not yet supported" menu item** (`ui/src/lib/shell/instance-actions.ts:155-163`). There are no description or labels either. Core `UpdateVm` rejects name changes (`lib.rs:1610`).
3. **The console is serial-only and bare.** It has no paste, no Ctrl-Alt-Del, no fullscreen, and no graphical (VGA) console (`VmConsoleToolbar.svelte:32-85`).
4. **Backups exist only as a placeholder page** (`ui/src/routes/backup-jobs/+page.svelte:16-21`). Tracked by E11 #873.
5. **Migration is pause-and-copy only.** Live migration is not available yet (`VmMigrateModal.svelte:33-35`). Tracked by E09 #871, P7-5/P7-6.
6. **"Local file upload" for images does not upload anything.** It registers a path and tells the operator to copy the file by hand (`ImportImageModal.svelte:73-87`).
7. **Networks cannot be deleted from the UI**, although the endpoint exists (`ui/src/lib/bff/endpoints.ts:26-30`). The exposure and policy buttons are disabled.
8. **The snapshot list goes stale after create/delete/restore** (`vm-detail-data.svelte.ts:73-118`: tab-activation fetch only). The **boot log says "Streaming"** but is fetched only once (`VmBootLogTab.svelte:13-18`).
9. **Bulk actions offer only start and shutdown** (`BulkInstanceActionBar.svelte:34-40`).
10. **There is no storage-pool or datastore view.** `/storage` redirects to the volume list.
11. **The maintenance page is read-only.** You cannot create a window there or act on a host.
12. **`/templates` redirects to `/images`**, so the template management UI never renders.
13. **CD-ROM/ISO attach, boot-order and cloud-init edits are missing in every layer.** Cloud-init can be set only at create time.

### 1.3 What is missing in `chvctl`

- **No VM changes after creation:** no `vm disk add|attach|detach|resize`, no `vm nic add|remove|set`, and no `vm rename` (`cmd/chvctl/src/commands/vm.rs:7-112`). `vm resize --cpu --memory` exists.
- **No `vm console`, `vm boot-log`, VM snapshot list/create/restore/delete, or `volume attach|detach|resize`**, even though the BFF supports all of them.
- **List commands cannot filter** (no `--state`, `--node` or `--name`). The UI can.
- **Safety:** destructive commands don't ask for confirmation and have no `--yes` (exceptions: lease release and clone reclaim). There is no `--dry-run`.
- **Configuration:** the server defaults to `http://localhost:8080` (`main.rs:123-132`). There are no `CHVCTL_SERVER`/`CHVCTL_TOKEN` environment variables, no profiles, and no TLS CA option.
- **Output:** the YAML is hand-built rather than real YAML (`output.rs:21-70`). Status text can be printed before JSON, which breaks `--output json | jq`.
- **Misleading messages and naming:** `volume delete` prints "deleted" while the work is still asynchronous (`volume.rs:327-329`). `vm reboot` corresponds to the API's `restart`. `volume clone --name` actually takes a target ID.
- **No shell completion. `docs/OPERATIONS.md:152-169` is out of date.**

### 1.4 Summary

The UI and CLI cover create, power and delete well. They are not a **day-2** tool. Once a VM exists, an operator cannot change its network, disks, size or name from the place where they look at the VM. Part of this is a UI gap only (P1, P3, P5, CPU/RAM form). The rest is a deliberate Core gap (P2, P4, rename) that the legacy-retirement programme (#1050, rows 8, 9 and 16) has to close anyway. The plan does the UI-only wins first, because they ship fast and need no backend risk. The Core work follows, as high-risk changes under `CONTRIBUTING.md` § "High-risk changes".

---

## 2. Hard rules for the implementing agent

1. **Use a branch per WP.** Create it from current `origin/main` and name it `feat/day2-<wp-id>-<slug>`. Never commit to `main`.
2. **Commit messages and PR bodies use `Refs #N`.** Never write close/fix/resolve before an issue number, even in a negative sentence. Check before every commit or PR: `grep -niE '\b(close[sd]?|fix(e[sd])?|resolve[sd]?)\b[^#]{0,40}#[0-9]+'`.
3. **Every UI mutation goes through `mutateWithRefresh()`** (`ui/src/lib/stores/mutation.svelte.ts:209`). Never call `refreshAll()` or `invalidatePattern()` directly from a page.
4. **Never introduce a second authority path.** On core-managed nodes, a new mutation must go through Core: `MutationCommand` → journal → executor → runtime. Do not add CP-only or legacy-reconciler effects. Do not add browser-to-daemon calls.
5. **Proto files under `/proto` are the source of truth.** Regenerate with `cargo build --workspace` and never hand-edit `gen/rust`. New Core operations need **additive** migrations, and their hashes must be pinned in `tests/fixtures/immutable-migrations.sha256`. Follow the pattern of `0014_pause_resume_operations.sql`.
6. **Phase B is high risk.** It touches lifecycle authority and data-loss paths. Each PR must disclose this and link test evidence, as `CONTRIBUTING.md:156-170` requires, and update the matching row of `docs/specs/ops/legacy-authority-retirement.md`.
7. **Svelte components stay under the size guard** (`npm run check:size`). Extract components instead of growing `+page.svelte`.
8. **Tell the truth.** Where Phase B is not done, the UI keeps showing a disabled control with the exact backend reason. Never hide a capability gap or pretend it works.
9. **Context hygiene.** Use `rg -n` and `sed -n 'A,Bp'`. Never read `gen/rust`, `target/` or `node_modules/`. Read the large files `agent_server.rs`, `process.rs`, `orchestrator.rs` and `cellhv-core-operations/src/lib.rs` **only in the line ranges** given here.

**Validation ladder for every WP:**
- UI work: `cd ui && npm run check && npm test`, then the e2e specs the WP names, then `npm run build`.
- Rust work: `cargo check -p <pkg>`, then `cargo test -p <pkg>`, then `cargo clippy -p <pkg> --all-targets -- -D warnings`.
- Before opening the PR: `cargo nextest run --workspace --no-fail-fast`, `cargo test --workspace --doc`, `cargo clippy --workspace -- -D warnings`, `cargo fmt --all --check` and the UI build. Run these per AGENTS.md whenever Rust changed.

---

## 3. Work packages

### WP0: File the tracking issues (agent, ~15 min, no code)

Create one GitHub epic, "Day-2 VM operations and ergonomics (WebUI + chvctl)", and one child issue per WP below. Copy each child's body from the WP's *Goal / Scope / Done when* text. Labels: Phase A and C get `enhancement`, with `p1` for A1, A2, A3 and A5. Phase B gets `enhancement,p1,pre-production` and links #1050 with the retirement row number. Record the issue numbers in §5 "Execution log" and commit that change to this plan.

### Phase A: UI-only and small BFF fixes (no new backend capability). Do these first.

#### A1: Instance detail refreshes itself; buttons follow the observed state (fixes P1 a and c)

- **Read:** `ui/src/routes/vms/[id]/+page.ts:150-185`, `ui/src/routes/vms/[id]/+page.svelte:50-100`, `ui/src/lib/webui/vm-detail-actions.ts:1-40`, `ui/src/lib/stores/live-state.svelte.ts:120-180`, `ui/src/lib/webui/freshness.ts:1-40`, `ui/src/lib/components/shell/AppShell.svelte:36-60`.
- **Change:**
  1. Add a small controller, `ui/src/lib/webui/vm-detail-refresh.svelte.ts`, that re-fetches the summary through the same `cachedFetch` key (`vms:detail:<id>`) with the cache bypassed.
     - Interval: **2 s while transitioning**, meaning `pendingAction` is set or desired ≠ observed. Otherwise **10 s**, matching inventory freshness.
     - Pause the timer while `document.hidden`, and stop it on navigation or destroy.
     - When polling fails, keep the last data and show the existing freshness/stale indicator. Never show a blank page.
  2. Replace "clear `pendingAction` when the request returns" with "clear `pendingAction` when the observed state reaches the target (for example start → Running) **or** the correlated task reaches a terminal status **or** 60 s pass". On timeout, show a non-blocking notice: "State not yet observed; still refreshing".
  3. Keep the derived policy in `vm-detail-power.ts` and `instance-actions.ts` exactly as it is: observed state stays authoritative.
- **Tests:**
  - Vitest for the controller: the intervals, hidden-tab pause, and pending cleared on observation, on terminal task and on timeout.
  - A new e2e case in `ui/tests/e2e/lifecycle-actions.spec.ts`. The fixture returns Stopped, Start is clicked, then the fixture returns Running. Assert that **within 5 s, Start is disabled and Shutdown/Restart are enabled, with no reload**.
  - Update the existing case around `:415-458` that expects Shutdown to stay enabled on an unchanged fixture.
- **Done when:** the e2e transition test passes and `npm run check`, `npm test` and the build pass.

#### A2: The task stream no longer drops long-running operations (fixes P1 b)

- **Read:** `crates/chv-webui-bff/src/handlers/tasks.rs:380-470`, `cmd/chv-controlplane/migrations/0001_initial.sql` (the `operations` table, which has `updated_at` and `completed_at`), and `rg -n "'succeeded'|'failed'|'cancelled'|\"succeeded\"" crates/chv-webui-bff/src/handlers/tasks.rs` to find the terminal status values.
- **Change:** select operations where `updated_at > now - 30s` **or** `status` is non-terminal. Use the existing terminal set; do not invent one. Emit each operation's latest status. Confirm that the `updated_at` format matches the `strftime` used in the query. Add the `LIMIT` the existing query uses, or a sensible bound, so a backlog of stuck operations cannot flood the stream.
- **UI (`ui/src/lib/stores/task-stream.svelte.ts:240-270`):** keep a slow 30 s safety poll for resources the detail page watches, even while the stream is open. This is defence in depth and stays cheap.
- **Tests:** a BFF unit or integration test in which an operation was requested 60 s ago, is still `running`, and then becomes `succeeded`; the stream emits that terminal event. A Vitest case for the safety poll.
- **Validation:** `cargo test -p chv-webui-bff`, clippy for that package, then the UI checks.
- **Done when:** the test proves the terminal event is delivered for operations older than 30 s.

#### A3: Compact "remote control" power toolbar (fixes P5)

- **Read:** `ui/src/lib/components/vms/VmDetailActions.svelte` (all of it), `ui/src/lib/components/shared/Tooltip.svelte:1-30,180-210`, `ui/src/lib/shell/instance-actions.ts:70-240`, `DESIGN.md` (the control-size and status sections only, found with `rg -n "control|icon" DESIGN.md`).
- **Change:**
  1. Render the power actions as **one segmented, icon-only group** with `role="group"` and `aria-label="Power controls"`, in this order: ▶ Start, ⏸ Pause/Resume, ⟳ Restart, ⏻ Shutdown (graceful). Then a **visually separated** ⚡ Force off (red on hover/focus, still with its confirmation dialog). Console becomes a separate icon button.
  2. Each button: 28 px (compact) or 40 px (coarse pointer), 16 px icon, `aria-label` with the action name, the shared `Tooltip` showing the name and the disabled reason, and a pending spinner on the button that is active. Disabled buttons stay focusable through `aria-disabled` so the reason can be read.
  3. The active state is highlighted. When observed is Running, Start is shown pressed or dimmed. The **passive status icon stays separate** from the buttons, as epic #1175 requires.
  4. Add **Pause/Resume** only if the backend accepts it. First check that `mutate_vm` actions `pause` and `resume` reach Core (`handlers/vms.rs:2110-2140` and `rg -n "\"pause\"" crates/chv-webui-bff crates/chv-controlplane-service | head`). If they don't, leave Pause out and record that in the PR.
  5. Migrate, Rename and Delete stay in "More". Delete keeps its type-to-confirm dialog.
- **Tests:**
  - Update `VmDetailActions.test.ts`: accessible names, tooltip text, `aria-disabled` reasons, and that the group has no labels.
  - The e2e specs `lifecycle-actions.spec.ts` and `ux15-shell-accessibility.spec.ts` (axe and keyboard) must pass.
  - Regenerate the UX16 screenshots only if the qualification runner requires it.
- **Done when:** all power actions are icon-only with accessible names and tooltips, Force off is visually separated and still confirmed, and the tests pass.

#### A4: Hardware tab, with CPU/memory edit for stopped VMs (UI only; backend exists)

- **Read:** `ui/src/lib/bff/vms.ts:75-95` (`resizeVm`), `crates/chv-webui-bff/src/handlers/vms.rs:1817-1880` (payload: `vm_id`, cpu, memory, and possibly `expected_generation`; confirm the field names there), `ui/src/lib/components/vms/VmDetailTabContent.svelte:95-120`.
- **Change:** turn the read-only "Configuration" tab into **Hardware**, made of small extracted components:
  - **Compute:** vCPU and memory, with an Edit button that opens a dialog. Edit is enabled only when observed and desired are both Stopped or Created. Otherwise it shows the backend's reason: "Live CPU/memory change is not supported; stop the instance first". Submit through `mutateWithRefresh(() => resizeVm(...))` and send `expected_generation`.
  - **Disks** and **Network** sections come from A5 and B1.
- **Tests:** Vitest for enablement and the payload. An e2e case for a stopped fixture: edit → payload asserted → refreshed values shown.
- **Done when:** a stopped VM can be resized from the UI and a running VM shows the disabled reason.

#### A5: Disks on the instance page: add, attach and detach (UI only; backend exists)

- **Read:** `ui/src/lib/bff/volumes.ts` (all of it), `ui/src/lib/components/volumes/VolumeActions.svelte:70-130`, `ui/src/routes/volumes/[id]/+page.svelte:25-95`, `crates/chv-webui-bff/src/handlers/volumes.rs:379-400,806-879`.
- **Change:** in Hardware → Disks, list the attachments. Use the existing `VmSummaryAttachments.svelte` data or the volume list filtered by `attached_vm_id`. Add three actions:
  - **Add disk:** a dialog asking for size, storage class and placement node (the VM's node). It calls `createVolume`, then `mutateVolume(action:'attach', vm_id)`, as two tracked operations shown in the task tray. If the attach fails, say clearly that the volume was created but not attached and offer "Attach" or "Delete volume". Never auto-delete.
  - **Attach existing:** a picker of unattached volumes on the same node.
  - **Detach:** a confirmation that names the volume and warns that the guest must not be using it. Keep the existing backend refusal text.
  - **Resize:** shown, but disabled while the volume is attached, with the real reason "Resize requires a detached local raw volume (online resize pending B3)". Link to the volume page, where a detached resize already works.
- **Tests:** Vitest for each dialog's payload and its partial-failure message. An e2e case on the mocked BFF: add disk → two mutation calls in order → the list refreshes.
- **Done when:** an operator can add, attach and detach disks without leaving the instance page.

#### A6: Smaller UI correctness fixes (one PR)

- **Snapshots:** after create, delete or restore, reload the snapshot list through the `mutateWithRefresh` `onSuccess` hook (`vm-detail-data.svelte.ts:73-118`).
- **Boot log:** either poll it every 3 s while the tab is visible and the VM is starting, or remove the word "Streaming" (`VmBootLogTab.svelte:13-18`). Polling is preferred.
- **Rename:** hide the disabled placeholder until B4 lands, or keep it with its tooltip reason. Do not leave an item that only says "Not yet supported".
- **Network delete:** add a Delete action to the network detail page, with confirmation, using the existing endpoint (`endpoints.ts:26-30`). Show the backend's refusal when the network still has attachments.
- **Tests:** a Vitest case for each change.

### Phase B: Core capabilities (high risk; aligns with #1050 rows 8, 9 and 16)

Each B-package follows the **snapshot end-to-end pattern**. Read only these anchors:

- proto: `proto/controlplane/control-plane-node.proto:515-520,884-885`
- BFF: `crates/chv-webui-bff/src/router.rs:524-534` and `handlers/snapshots.rs:128-195`
- adapter: `rg -n "snapshot" crates/chv-webui-bff/src/bff_mutations.rs | head`
- CP: `crates/chv-controlplane-service/src/lifecycle.rs:8948-8976` and `orchestrator.rs:4833-4845`
- agent → Core: `crates/chv-agent-core/src/agent_server.rs:8093-8169`
- runtime: `crates/chv-agent-runtime-ch/src/core_runtime.rs:3598-3668`
- For a topology change, copy **AttachVolume**: `cellhv-core-operations/src/lib.rs:1674-1749` and `core_runtime.rs:1463-1622`. It is the closest model: it changes the desired topology through the journal, hot-plugs a running VM, and stages the change for a stopped one.

#### B0: Fix the disk-resize endpoint bug in the agent (small, do first)

- `crates/chv-agent-runtime-ch/src/process.rs:10893-10908` sends `{"id","new_size"}` to `/api/v1/vm.resize-zone`. Change it to `/api/v1/vm.resize-disk`. Check the body schema `VmResizeDisk` against the pinned CH v53 API (`docs/specs/ops/cloud-hypervisor-reference.md:122` and the vendored OpenAPI if there is one: `rg -n "resize-disk|VmResizeDisk" docs crates | head`). Add a unit test that asserts the path and body. Update the reference document's "not exercised by CHV" note.
- **Done when:** the test passes. The PR states that this affects only the legacy path; core-managed fails closed until B3.

#### B1: Network attachments in Core: attach, detach and edit, stopped VM first

- **Goal:** on core-managed nodes, an operator can add a NIC, remove a NIC, or change a NIC's network on a **stopped** VM. Running-VM hot-plug comes in step 2.
- **Step 1, stopped VMs (next-boot topology):**
  1. Core: implement `MutationCommand::AttachNetwork` and `DetachNetwork` (`lib.rs:1750-1763`) on the `AttachVolume` model. Validate the attachment, enforce idempotency on `attachment_id`, compare-and-swap on `expected_generation`, and append to or remove from `current.networks` (find the field name with `rg -n "networks" crates/cellhv-core-types/src | head`). Add an additive migration and pin it.
  2. Executor/runtime: for a stopped VM, write the updated `vm-config.json` for the next VMM start, and ask nwd to create or delete the port (`proto/node/chv-nwd-api.proto:101-118`). If the nwd port is created but the journal entry fails, roll back the port, and the reverse; follow the claim pattern AttachVolume uses with stord.
  3. **"Edit NIC"** means detach plus attach in **one** Core operation (`ReplaceNetworkAttachment`), so a VM never ends up without a NIC. Model it explicitly; do not chain two operations from the UI.
  4. CP: remove the core-managed fail-closed rejection for `add_net` and `remove_device` (retirement row 8, P3-L1 admission) **only** for stopped VMs. Running VMs stay rejected with the typed `Unsupported` error and the message "stop the VM or wait for live NIC hot-plug".
  5. Add proto messages/RPCs if the existing `P:491-505` messages are not enough. Add BFF routes `/v1/vms/nics/attach|detach|replace` with operator/admin authorization and auditing, modelled on `handlers/snapshots.rs`.
  6. UI: Hardware → Network section with Add NIC (network picker, optional MAC), Remove and Change network, enabled only for stopped VMs. CLI: covered in C1.
- **Step 2, running hot-plug:** the runtime calls CH `vm.add-net` and `vm.remove-device` (the agent already has these: `agent_server.rs:7959-8045`, `process.rs:10837-10890`), and Core takes over the CP admission. Qualify on the nested-KVM lab (#480) before advertising a capability token, as row 5 did with `live-migration`.
- **Tests:**
  - Core unit tests: accept, idempotent replay, CAS conflict, and an invalid network.
  - A runtime test for a stopped VM writing the config and calling nwd, using a mock.
  - A CP admission test (stopped allowed, running refused), a BFF route test, and a UI e2e test.
- **Docs:** update retirement row 8 and `docs/specs/component` for nwd/agent if they describe the attachment model.
- **Done when:** step 1 is merged with evidence. Step 2 is a separate PR.

#### B2: Rename, description and labels

- Extend Core `UpdateVm`, or add a `UpdateVmMetadata` command, to allow `display_name`, `description` and `labels`. Keep the immutable `name`/ID if other parts depend on it; check with `rg -n "\.name\b" crates/cellhv-core-types/src | head`. Metadata changes never touch the VMM. Then add the BFF route, the UI (inline rename in the header, and a labels editor), the CLI command `vm set --name/--description/--label k=v`, and inventory search on labels.
- **Done when:** a rename shows up in the tree, the inventory and the detail page without a reload, thanks to A1.

#### B3: Resize attached disks: offline first, then online

- **Step 1, attached disk of a stopped VM:** widen Core `ResizeVolume` (retirement row 16) so it accepts volumes attached to a VM whose observed and desired state is Stopped. Keep growth-only and local raw qualification. Have stord grow the volume; the VM sees the new size at next boot.
- **Step 2, online:** for a running VM, grow the volume in stord first, then call CH `vm.resize-disk` (fixed in B0) through a Core operation. Fail closed when the backend class cannot grow online.
  - Guest filesystem growth is the operator's job. Show that note in the UI, because CHV does not touch the guest.
  - Gate this behind a capability token and qualify it on the lab first.
- **UI:** enable Resize in Hardware → Disks (A5) according to the capability. **CLI:** `vm disk resize` (C1).
- **Done when:** step 1 is merged. Step 2 is merged only after lab evidence exists.

#### B4: Live CPU/memory (later; design first)

Live CPU/memory changes need a create-time maximum (hot-plug reservation: `max_vcpus`, and a `hotplug_size` for memory) and guest qualification. Retirement row 7 says so explicitly. Write an ADR or spec addendum first: the defaults, the UI wording, and how a VM created without a reservation behaves (it can change only when stopped). Implement only after review.

### Phase C: chvctl parity and ergonomics

#### C1: VM changes after creation in the CLI (follows the A/B packages)

- **Read:** `cmd/chvctl/src/commands/vm.rs:1-120`, `cmd/chvctl/src/commands/volume.rs:1-130`, `cmd/chvctl/src/client.rs:40-110`, `cmd/chvctl/tests/contract.rs:1-60`.
- **Add:**
  - **Disks:** `vm disk list|add --size --class|attach <vol>|detach <vol>|resize <vol> --size`.
  - **NICs:** `vm nic list|add --network [--mac]|remove <nic>|set <nic> --network`. Add these only when B1 lands; until then, print the backend's `Unsupported` message.
  - **Volumes:** `volume attach|detach|resize`.
  - **VM snapshots:** `vm snapshot list|create|restore|delete`.
  - **Other VM commands:** `vm console` (WebSocket serial, attached to stdin/stdout, with Ctrl-] to detach) and `vm boot-log [--follow]`.
  - Keep `vm restart` as an alias of `reboot`.
- Every mutating command gets `--wait`, which reuses `task watch` (`task.rs:88-135`). Without `--wait`, print "accepted, task <id>" instead of "deleted".
- **Tests:** extend the contract harness (`tests/contract.rs`) to cover the route and body of every new verb.

#### C2: CLI ergonomics (one PR)

- **Configuration:** `CHVCTL_SERVER` and `CHVCTL_TOKEN` environment variables, and named profiles (`--profile`, with `[profiles.<name>]` in the config file). Keep the current default for backward compatibility, but print a hint when none is configured.
- **Safety:** destructive commands (delete, poweroff, detach, nic remove, force-*) ask `Type the name to confirm` on a TTY. `--yes` skips the prompt. Without a TTY and without `--yes`, they refuse.
- **Output:** with `--output json|yaml`, write only machine output to stdout and send status to stderr. Generate real YAML with a serializer. Check whether the workspace already has one; if a new dependency is needed, coordinate with #1024 (serde-saphyr) and don't add a different YAML crate.
- **Filters:** `vm list --state --node --name --label`, using the same BFF filter parameters as the UI (`ui/src/lib/webui/route-cache-key.ts:33-59`).
- **Completion:** `chvctl completion bash|zsh|fish` (clap_complete; check that the dependency policy allows it).
- **TLS:** a `--ca-cert` option and its environment variable.
- **Docs:** regenerate the command table in `docs/OPERATIONS.md:152-169` and `docs/specs/ops/chvctl-cli-spec.md`.

### Phase D: already tracked elsewhere; link, don't duplicate

| Gap | Where it is tracked |
|---|---|
| Backup/restore | E11 #873 |
| Live migration | E09 #871 (P7-5/P7-6 handover branch `origin/docs/p7-5-p7-6-handover`) |
| Snapshots/clone | E04 #866 |
| Rolling upgrade/evacuation | E10 #872 |

To file as new issues in WP0 (backlog):

- Graphical (VGA) console, plus paste, Ctrl-Alt-Del and fullscreen on the serial console.
- Real image upload (streamed through the BFF to stord, with a checksum).
- A storage-pool/datastore view.
- Maintenance window actions.
- Bulk migrate/snapshot/delete.
- The unreachable `/templates` route.
- ISO/CD-ROM attach and boot-order edit.

---

## 4. Order and dependencies

```
WP0 ─► A1 ─► A2 ─► A3 ─► A4 ─► A5 ─► A6        (UI-only, ship one by one)
        │                     │
        └────────► C2 ◄────────┘                 (CLI ergonomics, independent)
B0 ─► B1(step1) ─► B2 ─► B3(step1) ─► C1 ─► B1(step2)/B3(step2) after lab ─► B4 (design)
```

- A1 and A2 together fix the reported "buttons don't update" problem. Ship them first, as two PRs.
- Phase B runs in parallel with Phase A, but needs a reviewer for Core and retirement-matrix changes. Coordinate with the P7-5 live-migration work on the same files (`orchestrator.rs`, `agent_server.rs`). Rebase often and don't run both in the same session.
- C1's NIC verbs wait for B1, and its resize verb for B3. The disk add/attach/detach verbs can ship with A5.

---

## 5. Execution log (append-only)

| Date | WP | Outcome | PR / issue | Notes |
|---|---|---|---|---|
| 2026-12-22 | plan | Critique and plan created from verified code at `16edcdb4` | this commit | No code changed |
| 2026-12-22 | WP0 | Filed tracking epic #1193 with child issues A1 #1194, A2 #1195, A3 #1196, A4 #1197, A5 #1198, A6 #1199, B0 #1200, B1 #1201, B2 #1202, B3 #1203, B4 #1204, C1 #1205, C2 #1206 and backlog #1207–#1213 | #1193 | Issues created with required labels; Phase B links #1050 retirement rows; no code changed |
| 2026-12-22 | A2 | Long-running task stream retention and 30 s UI safety poll | #1214 (issue #1195) | Branch `feat/day2-a2-task-stream`; BFF stream keeps recent/non-terminal rows with bounded LIMIT and coalesced ordering, task-list `terminal_within`/`resource_kinds` filters and `event_unix_ms`; UI safety poll with bounded occurrence dedupe and watched-resource scoping; workspace nextest 6229 passed, workspace clippy/doc and UI check/tests/build green |
| 2026-12-22 | A1 | Instance detail self-refresh and observed-state action clearing | #1215 (issue #1194) | Branch `feat/day2-a1-detail-refresh`; controller force-revalidates detail cache at 2 s/10 s, pauses while hidden, retains ready data on transient failures, clears pending on observed target/terminal task/timeout notice; cachedFetch invalidation/ordering hardening; UI check (0 errors/warnings, size guard), 166 files/1483 Vitest tests, build and 19 lifecycle e2e tests green |
| 2026-12-22 | A3 | Compact icon-only power toolbar with Pause/Resume, tooltips, pending/disabled states and sidebar context-menu grouping | #1216 (issue #1196) | Branch `feat/day2-a3-power-toolbar`; retained "Power Off" label and restored `poweroff.placement='menu'` grouping; UI check/Vitest/build green; fixed E2E selector shadowing from hidden tooltip text with exact text matching |
| 2026-12-22 | A4 | Hardware tab with stopped-VM CPU/memory edit | #1218 (issue #1197) | Branch `feat/day2-a4-hardware-tab`; edits via `mutateWithRefresh()`, rejects no-op edits, sends changed dimensions only, rounds decimal memory to whole bytes; `expected_generation` is optional metadata ignored by the current BFF and provides no CAS protection |
| 2026-12-22 | A6 | UI correctness: snapshot refresh on mutations, silent abortable boot-log polling, rename placeholder removal, network delete action | #1219 (issue #1199) | Branch `feat/day2-a6-ui-correctness`; snapshot delete uses real synchronous BFF response (`skipOperationNormalization`), rename placeholder/remnants removed, network delete dialog/tests added; resolved merge conflicts with A3/A4/B0/C2 and passed UI check/Vitest/build and relevant Playwright suites |
| 2026-12-22 | B0 | Correct legacy agent disk-resize endpoint and body | #1217 (issue #1200) | Branch `feat/day2-b0-disk-resize-endpoint`; agent uses `PUT /api/v1/vm.resize-disk` with `{"id","desired_size"}` and unit assertions; core-managed resize remains fail-closed pending B3; workspace nextest 6230 passed, 33 skipped |
| 2026-12-22 | C2 | chvctl config profiles, confirmation/`--yes`, output hygiene, filters, completion, TLS CA and truthful `--label` rejection | #1220 (issue #1206) | Branch `feat/day2-c2-cli-ergonomics`; `--label` rejected because BFF/VM schema lacks VM labels; `volume migrate --wait` emits one combined accepted/status document with failure/timeout; overflow-safe `--timeout` validation before POST/watch; workspace nextest 6284 passed, 33 skipped; doc/clippy/fmt, chvctl tests, docs checks and UI build green |

## 6. Next execution batch plan (2026-12-22)

This batch completes the independent Phase A UI work and starts the low-risk
Phase B/C stepping stones that do not depend on A4/A5 landing first. Each WP is
implemented in its own worktree, passes a read-only review loop until clean,
and is then opened as a separate PR from current `origin/main`.

### Scope for this batch

| WP | Issue | Branch | Primary scope | Validation |
|---|---|---|---|---|
| A3 | #1196 | `feat/day2-a3-power-toolbar` | Compact icon-only power group, Pause/Resume, tooltips, pending/disabled states, More menu, e2e/accessibility updates | UI check (size guard), Vitest, build, lifecycle-actions and ux15 e2e |
| A4 | #1197 | `feat/day2-a4-hardware-tab` | Hardware tab with stopped-VM CPU/memory edit through `mutateWithRefresh`, `expected_generation` payload, disabled live-resize reason, focused tests | UI check (size guard), Vitest, build, relevant e2e |
| A6 | #1199 | `feat/day2-a6-ui-correctness` | Snapshot refresh on mutations, boot-log polling vs truthful Streaming label, rename placeholder truthfulness, network delete action | UI check (size guard), Vitest, build, relevant e2e |
| B0 | #1200 | `feat/day2-b0-disk-resize-endpoint` | Fix agent legacy `resize_disk` to `/api/v1/vm.resize-disk`, assert path/body in unit test, update CH reference note | targeted cargo check/test/clippy plus workspace checks required for Rust changes |
| C2 | #1206 | `feat/day2-c2-cli-ergonomics` | chvctl env/profiles, confirmation/`--yes`, clean JSON/YAML stdout, filters, completion, TLS CA, output/docs truthfulness | targeted chvctl checks plus workspace Rust checks; CLI contract tests |

### Explicitly deferred

- **A5 #1198** — waits for A4's Hardware tab to land; implementing it from
  current `main` would either duplicate A4's component tree or create a stacked
  branch, which breaks the branch-per-WP rule.
- **B1 #1201, B2 #1202, B3 #1203** — sequential high-risk Core/lifecycle
  packages; need retirement-row updates, additive migration pinning and
  high-risk disclosure as separate PRs after B0.
- **B4 #1204** — design/ADR first; no implementation in this batch.
- **C1 #1205** — split by dependency after A5/B1/B3.

### Review and completion gates

1. Run validation named for the WP; record exact commands and results.
2. Run a read-only review loop on each branch covering correctness, scope,
   hard-rule compliance, accessibility, error/disabled-state truthfulness and
   test quality; fix findings and re-review until clean.
3. Before commit/PR, run the forbidden-closing-keyword grep from §2 and use
   `Refs #N` only. Never stage generated `gen/rust` or untracked test output.
4. Open each PR separately after its review loop is clean, with validation
   evidence and stated known limitations. Do not merge in this batch unless
   separately instructed.
5. Append §5 execution rows when each WP completes.

## 7. Next execution batch plan (2026-12-22, follow-up batch)

This batch lands the remaining independent low-risk work unlocked by the first
batch: the Hardware → Disks UI, the C1 CLI slice that does not depend on B1/B3,
and the B4 live-compute design ADR. The high-risk Core track (B1 step 1, B2,
B3 step 1, C1b) remains a separate sequential track after this batch.

### Scope for this batch

| WP | Issue | Branch / worktree | Primary scope | Validation |
|---|---|---|---|---|
| A5 | #1198 | `feat/day2-a5-instance-disks` / `/root/chv-a5` | Hardware → Disks lists attachments; Add disk creates then attaches as two tracked operations with explicit partial-failure recovery (no auto-delete); Attach existing picker filtered to same-node unattached volumes; Detach confirmation; Resize shown disabled while attached with the truthful reason and volume-page link; Vitest payload/partial-failure tests and mocked-BFF e2e | UI check (size guard), Vitest, build, relevant Playwright e2e |
| C1a | #1205 (slice) | `feat/day2-c1a-cli-vm-changes` / `/root/chv-c1a` | chvctl only: `vm disk list/add/attach/detach`, `volume attach/detach/resize`, `vm snapshot list/create/restore/delete`, `vm console` (WebSocket serial with Ctrl-] detach), `vm boot-log [--follow]`, `vm restart` alias; `--wait`/timeout + truthful accepted output on mutations, destructive confirmation wiring; update CLI docs/command tables and contract tests. Exclude NIC verbs (B1) and attached-disk resize (B3); no new YAML crate | targeted `cargo fmt/check/test/clippy -p chvctl`, workspace checks needed by shared manifests, docs checks |
| B4 | #1204 | `feat/day2-b4-live-compute-adr` / `/root/chv-b4` | Design-only ADR-052 for live CPU/memory: create-time `max_vcpus` and memory hotplug reservation defaults, UI wording/capability truthfulness, stopped-only behavior for VMs without reservation, qualification/lab gate, retirement row 7 and ADR index linkage; no implementation or capability claim | `python3 scripts/check-adr-identifiers.py` plus docs link/reference checks |

### Deferred to the high-risk track

- **B1 #1201 step 1**, **B2 #1202**, **B3 #1203 step 1**, and **C1b** (NIC and
  attached disk resize verbs) remain separate PRs with Core/retirement-matrix
  review, additive migration pinning, and high-risk disclosure where required.
- **B1 step 2** and **B3 step 2** remain gated on nested-KVM lab evidence.

### Execution and review gates

1. Each WP runs in its own worktree based on current `origin/main`; subagents
   implement independently without touching generated `gen/rust` or unrelated
   files.
2. Run the validation above and record exact commands/results; fix failures
   before review.
3. Run a read-only review loop on each branch covering correctness, scope,
   hard-rule compliance, accessibility/truthfulness, payload/route contracts,
   and test quality; fix findings and re-review until clean.
4. Run the forbidden-closing-keyword grep from §2 before commit/PR; use
   `Refs #N` only.
5. Open one PR per WP after review is clean; do not merge without separate
   instruction. Append §5 rows when PRs are opened.

## 8. High-risk track plan 1: B1 #1201 step 1 (stopped-VM network attachments)

This plan implements only **B1 step 1**: attach, detach and single-operation
replace of a VM NIC on a **stopped** VM on core-managed nodes. Running-VM
hot-plug (step 2), B2 #1202, B3 #1203 and C1b/NIC CLI verbs stay deferred.
Implement in a fresh worktree from current `origin/main` after the §7 batch is
merged; run a read-only review loop until clean before opening the PR.

### Scope for this WP

| WP | Issue | Branch / worktree | Primary scope |
|---|---|---|---|
| B1 step 1 | #1201 | `feat/day2-b1-network-attachments` / `/root/chv-b1` | Core network attach/detach/replace authority + additive migration; executor/runtime stopped-VM config write + nwd port create/delete with rollback; CP stopped-only admission; BFF `/v1/vms/nics/attach|detach|replace`; UI Hardware → Network; retirement row 8 + component docs |

### Design contract

1. **Core operations** (`crates/cellhv-core-operations/src/lib.rs`,
   `crates/cellhv-core-types/src/lib.rs`):
   - Implement `MutationCommand::AttachNetwork` and `DetachNetwork` on the
     exact `AttachVolume`/`DetachVolume` model (`lib.rs:1674-1748`):
     validate `NetworkAttachmentRef`; CAS on `expected_generation` through
     `expected_next`; idempotent replay on `attachment_id` (matching
     attachment advances version and converges; conflicting attachment under
     the same id is `Invalid`); a VM may have multiple NICs on one network, so
     uniqueness is by `attachment_id` only. Append to/remove from
     `VmDefinition.networks` and call `definition.validate()`.
   - Add `ReplaceNetworkAttachment { vm_id, attachment_id, attachment }` as
     one Core `MutationCommand` / `OperationKind::ReplaceNetworkAttachment`:
     require the existing `attachment_id`, replace that entry atomically (no
     intermediate no-NIC definition), validate the new attachment and
     `VmDefinition`. A missing target is `Invalid`; same-attachment replay is
     idempotent; different `attachment.network_ref` allowed; keep the
     caller-supplied `attachment.attachment_id` equal to the replaced id or
     define explicit rejection. Do not chain attach+detach from the UI.
   - Add an **additive** migration `0017_network_attachment_operations.sql`
     (operation journal kind/aux metadata support needed by the new Core
     operation and executor claim/recovery), with `include_str!` wiring in
     `cellhv-core-store/src/lib.rs` and the SHA-256 pinned in
     `tests/fixtures/immutable-migrations.sha256`. Never edit a pinned
     existing migration.
   - Core unit tests: accept, idempotent replay, CAS conflict, invalid
     network attachment, duplicate `attachment_id` conflict, replace success
     and missing-target rejection, `UpdateVm` still refuses topology changes.

2. **Executor / runtime** (`crates/chv-agent-core/src/agent_server.rs`,
   `crates/chv-agent-core/src/legacy_core_adapter.rs`,
   `crates/chv-agent-runtime-ch/src/core_runtime.rs`):
   - Follow the `AttachVolume`/`DetachVolume` claim pattern with stord
     (`lib.rs`/`agent_server.rs` around the Core topology adapter; see
     `got`/`claim` outcome helper used by `await_core_topology_outcome`).
   - Only **stopped** VMs are eligible at runtime: check observed/desired
     power state under the per-VM lock; a running VM returns typed
     `Unsupported` (`"stop the VM or wait for live NIC hot-plug"`).
   - Attach/replace: ensure network topology/firewall via the existing
     network path, ask nwd `AttachVmNic` (`proto/node/chv-nwd-api.proto:101`),
     write the updated `vm-config.json`/persisted definition for the next
     start (existing `restore_marker` helpers), and claim completion. If the
     nwd port was created but config/claim fails, roll the port back with
     `DetachVmNic`; if config was written but nwd fails, restore the previous
     config. Replace must delete the old port only after/alongside creating
     the new one with a rollback path that never leaves the VM without a NIC.
   - Detach: delete the nwd port, update the persisted config, claim; reverse
     rollback if either side fails. Idempotent when the port is already gone.
   - Runtime test with a mock runtime/nwd for a stopped VM asserting config
     update + nwd create/delete + rollback in both failure directions; running
     VM refused typed.

3. **Control plane** (`crates/chv-controlplane-service/src/lifecycle.rs`,
   `server.rs`, `orchestrator.rs`, proto):
   - Add additive proto messages/RPCs or reuse the existing carriers only
     where they carry the full attachment and replace semantics; prefer
     explicit attachment-bearing messages over legacy `net_id`/`device_id`
     strings. Regenerate with `cargo build --workspace`; never hand-edit
     `gen/rust`.
   - On core-managed nodes, `add_net`/`remove_device` (and replace) are
     admitted **only** when the VM's durable desired/observed state proves it
     is stopped; running/unreachable/missing-state fails closed with typed
     `Unsupported` and message `"stop the VM or wait for live NIC hot-plug"`.
     Remove the core-managed `reject_core_managed_undispatchable` refusal for
     these verbs only in the stopped case. Legacy path behavior stays intact;
     no second authority path.
   - Dispatch through the existing Core operation adapter/journal; add CP
     admission tests: stopped allowed, running refused with typed
     `Unsupported`, legacy behavior preserved.

4. **BFF** (`crates/chv-webui-bff/src/handlers/vms.rs` or new
   `handlers/vm_nics.rs`, `router.rs`, `audit.rs` wiring, types):
   - Routes `POST /v1/vms/nics/attach`, `/v1/vms/nics/detach`,
     `/v1/vms/nics/replace`, modelled on `handlers/snapshots.rs` mutation
     handling: `require_operator_or_admin`, audit ticket with resource
     `"vm"`/id, ownership/authorization consistent with existing VM mutations,
     dispatch through the CP (no browser-to-daemon), truthful accepted task
     response and typed relay of `Unsupported`.
   - BFF route tests: authz (viewer denied/operator/admin allowed), audit
     recorded, payload validation, typed 501/Unsupported relay.

5. **UI** (`ui/src/lib/components/vms/VmHardwareTab.svelte` plus a bounded
   new `VmNetworkSection.svelte` under ~300 lines, `ui/src/lib/bff/vms.ts`,
   `endpoints.ts`, `types.ts`, `vm-detail-data.svelte.ts`/model, tests):
   - Hardware → Network section lists attached NICs from the same attachment
     truth as `VmSummaryAttachments.svelte`; Add NIC opens a network picker
     with optional MAC; Remove with confirmation; Change network uses the
     single `replace` operation.
   - Actions enabled only when the VM is stopped; when running, disabled with
     the truthful reason `"stop the VM to change network attachments"`.
   - All mutations use `mutateWithRefresh()` only; no direct
     `refreshAll()`/`invalidatePattern()` in pages.
   - Vitest payload/disabled-state tests and a mocked-BFF Playwright e2e for
     stopped-VM add/remove/change and running-VM disabled reason.

6. **Docs and evidence**:
   - Update `docs/specs/ops/legacy-authority-retirement.md` row 8 to reflect
     Core-managed stopped-VM network attach/detach/replace with running-VM
     hot-plug still deferred to step 2.
   - Update `docs/specs/component/` for nwd/agent attachment/config behavior
     where it describes the model.
   - Record high-risk disclosure and verification evidence in the PR.
   - Validation: targeted Core/store/agent/runtime/CP/BFF/UI checks and tests,
     then workspace `cargo nextest run --workspace --no-fail-fast`,
     `cargo test --workspace --doc`, `cargo clippy --workspace -- -D warnings`,
     `cargo fmt --all -- --check`, UI check/Vitest/build, relevant Playwright
     e2e, migration hash pin check, and proto regeneration check.

### Explicitly deferred

- **B1 step 2** (running-VM live NIC hot-plug/capability claim) — separate PR
  after nested-KVM lab qualification.
- **B2 #1202**, **B3 #1203 step 1**, **C1b** (NIC CLI verbs and attached-disk
  resize) — separate sequential PRs.
