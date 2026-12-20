# SMB VMware Exit Assessment — CHV Compatibility and Fit

**Assessment date:** 2026-12-08  
**Assessed tree:** `f0a505bd` (`v0.4.0-rc.17` tag; `VERSION` = `0.4.0`)  
**Assessment type:** Requirements-driven compatibility and production-fit review  
**Audience:** SMB owner/IT lead, architect, or procurement team evaluating CHV as a VMware replacement

> **Evidence rule.** This assessment uses the repository's own capability tiers
> (`QUALIFIED — KVM-VERIFIED`, `CI-VERIFIED`, `CODE-SUPPORTED, UNQUALIFIED`,
> `DESIGN-ONLY`, `UNSUPPORTED/ABSENT`) rather than marketing language. A feature
> that exists in code but has no qualified path is scored as Partial or Gap, not
> Met. The authoritative supported envelope is
> [`docs/DEPLOYMENT-ARCHITECTURE.md`](../DEPLOYMENT-ARCHITECTURE.md) §7.

> **Post-assessment update (2026-12-11).** Access-mode VLAN networking landed
> after this assessment (E03, PR #896): a network may carry one `vlan_id`
> (1-4094) on a declared uplink, and `chvctl network create` exposes `--vlan`,
> `--uplink`, `--dhcp`, `--mtu`, `--l2-segment`, `--migratable`, `--role`, and
> `--untagged`. Statements below that VLAN tagging does not exist describe the
> assessed tree (`f0a505bd`) and are retained as the historical snapshot.
> Issue #517 is closed by E03 plus the #899 UI field; this is lab/contract
> evidence, not cross-host fabric qualification.

> **Post-assessment update (2026-12-11, nested lab).** A nested lab was stood
> up on a single AMD EPYC host (itself an L1 KVM guest): three L2 node VMs on
> dedicated management/storage/migration bridges, nested KVM usable inside
> each, and an L3 guest booting under CHV. One tenant VM created and started
> through the CHV lifecycle path reached a login prompt; nwd's default-drop
> policy still gates tenant data-plane reachability. CHV `0.4.0` packages were
> exercised, including single-host enrollment after the #900 identity fix.
> This is **lab-only**: not bare-metal KVM qualification, not a 3-/5-node
> cluster, and it does not close E08/E09/E12 HA-lite. The production verdict
> and scores above are unchanged. Evidence:
> [E12 nested lab](../evidence/cluster-1.0/E12-nested-lab.md).

---

## 1. Executive summary

### Verdict

**CHV is not a viable primary replacement for a multi-host SMB VMware vSphere estate today.** It is a promising single-host, Linux-first, API-driven Cloud Hypervisor control plane with a clean architecture and unusually honest engineering documentation. It is currently a **Technical Preview** with **no stable v0.4.0 release**, **no completed field-qualification window**, and hard architectural gaps in exactly the areas an SMB relies on: multi-host operation, HA, live migration, backup/restore, shared storage, VLAN networking, snapshots, Windows guest support, and VMware import.

For a **single-host lab, dev/test, edge, or Linux-only pilot**, CHV can be a credible low-cost option. For a **2–4 host production SMB running mixed Linux/Windows workloads with HA, backups, VLANs, and a VMware exit deadline**, it fails the must-have gates.

### Headline result

| Measure | Result |
|---|---|
| Must-have gates passed (of 18) | **4** |
| Requirements fully met (of 121) | **22 (18.2%)** |
| Requirements partial (of 121) | **38 (31.4%)** |
| Requirements gap/absent (of 121) | **58 (47.9%)** |
| Requirements unverified (of 121) | **2 (1.7%)** |
| Requirements not applicable (of 121) | **1 (0.8%)** |
| Weighted fit — SMB production replacement | **≈ 32 / 100** |
| Weighted fit — single-host Linux lab/edge | **Conditional fit** (different weight set; see §14.2) |
| Commercial license cost | **Very strong** (Apache-2.0, no per-core fee) |
| Production readiness evidence | **Weak** (Technical Preview; no stable 0.4.0; rc candidates unqualified) |

The scores are indicative decision aids, not a substitute for a hands-on pilot. The gate result is the decisive output: **4 of 18 must-haves pass**, and the failures are architectural, not configuration gaps.

### The five findings that decide the outcome

1. **Multi-host is architecturally impossible as coded.** The control plane dispatches to agents over a local Unix socket (`UnixStream::connect`), and the agent has no TCP gRPC listener. ADR-029 designs a fix but is explicitly **not implemented**. A 3-host SMB cluster therefore has no supported topology. Evidence: `docs/DEPLOYMENT-ARCHITECTURE.md` §3.3; `crates/chv-controlplane-service/src/node_client.rs:257`; `crates/chv-agent-core/src/agent_server.rs:357`.
2. **There is no HA and no practical live migration.** ADR-011 explicitly rejects control-plane HA; there is no host failover, no DRS, and no automatic VM restart. Migration is pause-first stop-the-world only, and cross-host migration is unreachable because multi-host dispatch is absent. Evidence: `docs/DEPLOYMENT-ARCHITECTURE.md` §5 UC-9 and §7; `docs/specs/component/live-migration-spec.md`.
3. **Backup/restore is hard-fenced with `501 NOT_IMPLEMENTED`.** There is no tenant-data backup engine, no restore validation, no CBT/VSS integration, and no Veeam-style vendor path. Tenant-data protection is explicitly the operator's responsibility. Evidence: `crates/chv-webui-bff/src/handlers/backups.rs:25`; `crates/chv-controlplane-service/src/backup_worker.rs:492`; `docs/OPERATIONS.md` §Backup and Restore.
4. **Networking cannot join an existing VLAN-segmented SMB LAN.** VLAN tagging "does not exist at any layer of the platform today" (#517); the store's `vlan_id` is always `None`. Tenant firewall rendering is IPv4-only and rejects IPv6 CIDRs. Evidence: `docs/specs/ops/chvctl-cli-spec.md`; `crates/chv-controlplane-store/src/networks.rs:27`; `crates/chv-nwd-core/src/firewall.rs:921`.
5. **There is no VMware import and Windows is unqualified.** `vm import` accepts **qcow2 only** and validates the qcow2 magic; there is no VMDK/OVA/OVF path and no guest-conversion tooling. Windows is only "possible" through firmware boot; there is no virtio-win/guest-tools integration, no Secure Boot/vTPM, no graphical console, and the optional guest agent explicitly does not claim Windows. Evidence: `crates/chv-webui-bff/src/handlers/imports.rs:79`; `docs/specs/adr/022-dual-vm-boot-model.md`; `docs/specs/contracts/chv-vm-boot-contract-v1.md` §24; `docs/specs/component/chv-monitor-agent-spec.md:17`.

### Recommendation

- **Do not select CHV as the primary VMware replacement for a multi-host, mixed-OS, HA-requiring SMB in 2026.**
- **Do select CHV for a bounded single-host Linux lab/edge pilot** only if you accept: no HA, no native backup, no snapshots, no VLANs, no Windows production support, and no vendor SLA.
- **Re-evaluate CHV when** all of the following are true: stable `v0.4.0` plus a completed field window; ADR-029 multi-host implemented and qualified; backup/restore implemented and restore-tested; VLAN support (#517); snapshot/clone available in the shipped core-managed mode; Windows qualification with virtio-win and a graphical console; and a commercial support/SLA offering.
- **Evaluate in parallel** Proxmox VE, XCP-ng + Xen Orchestra, Hyper-V (if Windows-centric), and Nutanix AHV (if HCI budget exists). On the must-have gates below, those products are materially closer to a vSphere replacement today.

---

## 2. SMB profile and assumptions

Because "SMB" spans 5 to 500 employees, the assessment uses an explicit **baseline profile** and then tests sensitivity to smaller and larger profiles. Replace the assumptions with your real numbers before using the scores for procurement.

### 2.1 Baseline profile (used for the primary score)

| Dimension | Assumption |
|---|---|
| Size | 150–300 employees; 2–4 IT staff, generalists rather than KVM specialists |
| Virtualization estate | 3 hosts, ~40 VMs; 70% Linux, 30% Windows Server |
| Critical workloads | Domain controller/DNS/DHCP, file server, ERP/accounting, line-of-business app, database, web/API, backup server |
| Current platform | VMware vSphere Essentials Plus or equivalent, vCenter, vMotion, HA, Veeam backup, NAS/SAN datastore |
| Network | Flat core plus 3–6 VLANs (servers, storage, management, guest, DMZ); 802.1Q trunking to hosts |
| Availability | Business hours 99.5%+; ERP/DC 24×7; RTO 4 h critical / 24 h standard; RPO 24 h standard / 1 h critical |
| Compliance | GDPR-style data protection, audit logging, least privilege; no PCI-DSS/SOC2 necessarily |
| Skills | Comfortable with Windows/AD and basic Linux; limited KVM/Cloud Hypervisor depth |
| Driver | Broadcom licensing cost/uncertainty; desire to avoid a forced subscription bundle; appetite for open source |

### 2.2 Sensitivity profiles

| Profile | Description | Likely CHV fit |
|---|---|---|
| **P0 — Single-host lab/dev** | 1 host, 3–8 Linux VMs, disposable data, no HA/backup requirement | **Conditional fit** (best case) |
| **P1 — Single-host edge** | 1 host, 5–15 Linux VMs, remote site, no Windows, cold spare acceptable | **Conditional fit** with operational workarounds |
| **P2 — Small production, 2 hosts** | 2 hosts, 15–30 mixed VMs, HA/backup desired | **Not fit** (multi-host + HA + backup gaps) |
| **P3 — Baseline SMB** | 3 hosts, ~40 mixed VMs, HA/backup/VLAN required | **Not fit** |
| **P4 — Regulated/24×7** | Any size, audit/compliance/SLA required | **Not fit** (no support SLA, compliance evidence gaps) |

---

## 3. Method and evidence base

### 3.1 Sources reviewed

- Product scope and status: `README.md`, `docs/release/current-status.md`, `PHASED_IMPLEMENTATION_PLAN.md`
- Architecture and supported envelope: `docs/ARCHITECTURE.md`, `docs/DEPLOYMENT-ARCHITECTURE.md` (§3.3, §5, §7, §9)
- Component contracts: `docs/specs/component/chv-agent-spec.md`, `chv-stord-spec.md`, `chv-nwd-spec.md`, `live-migration-spec.md`
- ADRs: 001, 004, 011, 012, 013, 015, 018, 021, 022, 028, 029
- Operational surfaces: `docs/specs/ops/mode-feature-matrix.md`, `chvctl-cli-spec.md`, `compatibility-matrix.md`, `docs/OPERATIONS.md`, `docs/OBSERVABILITY.md`
- Security and gap records: `docs/GAP_ANALYSIS.md`, `docs/production-readiness-report.md`, `SECURITY.md`
- Code-level confirmation: node dispatch, backup fence, snapshot gate, network schema, import validation, storage backend destroy paths, template clone path

### 3.2 Status vocabulary

| Status | Meaning in this report |
|---|---|
| ✅ Met | Exists and is supported in the qualified envelope, or is a clear commercial/legal strength |
| 🟡 Partial | Exists but is unqualified, single-host-only, manual, incomplete, or requires workarounds |
| ❌ Gap | Absent, explicitly unsupported, hard-fenced, or architecturally impossible today |
| ❓ Unverified | Insufficient evidence to claim either way |
| ➖ N/A | Not applicable to the baseline profile |

### 3.3 Scoring model

Each requirement is scored 0–4 internally (0 absent, 1 minimal, 2 partial, 3 adequate, 4 strong), then weighted by category. Two scenarios are scored because the answer depends heavily on profile:

- **Scenario A — SMB production replacement (baseline P3):** weights favor HA/DR, migration, networking, storage, Windows, support.
- **Scenario B — single-host Linux lab/edge (P0/P1):** weights favor cost, lifecycle, API/UI, local storage; HA/backup de-emphasized.

The scores are **indicative**; the must-have gate table in §6 is the authoritative pass/fail.

---

## 4. Requirements catalog

Priority: **M** = must-have for the baseline SMB production replacement; **S** = should-have; **C** = could-have/nice-to-have.  
The catalog is written as acceptance criteria so it can be reused as an RFP/scorecard.

### R1 — Business and commercial

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R1.1 | Predictable licensing cost | M | No per-core/per-socket renewal shock; total license cost known for 3 years |
| R1.2 | Commercial support with SLA | M | 24×7 or 9×5 vendor support, defined response/restore targets, escalation path |
| R1.3 | Product viability and roadmap | M | Vendor/community committed to the platform; roadmap credible for 3–5 years |
| R1.4 | Skills availability and training | M | Local/partner skills available; training and certification path; documentation |
| R1.5 | TCO within budget | S | 3-year TCO at or below current platform, including labor and tooling |
| R1.6 | Exit/lock-in risk | S | Data and VM images portable; no proprietary format trap |
| R1.7 | Procurement/legal | S | Clear license, indemnity, export, and compliance position |

### R2 — Platform and scale

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R2.1 | Supported host OS and hardware | M | Supported HCL; OS lifecycle; x86_64 and (if needed) arm64 |
| R2.2 | Multi-host cluster | M | 2–4 hosts under one control plane; add/remove hosts without downtime |
| R2.3 | Scale and density | M | Evidence for ~40–100 VMs and expected IOPS/throughput |
| R2.4 | CPU features | S | VT-x/AMD-V, NUMA, hugepages, CPU model/feature masking |
| R2.5 | GPU/PCI passthrough | C | Supported passthrough for GPU or specialized PCI cards |
| R2.6 | ARM support | C | arm64 hosts/guests if required by workload |
| R2.7 | Power management | C | Host power capping/monitoring, UPS integration |

### R3 — Compute and guest OS

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R3.1 | VM lifecycle | M | Create/start/stop/reboot/delete, idempotent, with console and task visibility |
| R3.2 | Linux guest support | M | Modern Linux distros boot, network, and run production workloads |
| R3.3 | Windows guest support | M | Supported Windows Server versions, virtio drivers, guest tools, activation, stable reboot |
| R3.4 | UEFI/Secure Boot/vTPM | S | UEFI boot; Secure Boot; vTPM for BitLocker/Windows 11 where required |
| R3.5 | Graphical console | S | VNC/SPICE or equivalent for OS install, recovery, and Windows troubleshooting |
| R3.6 | Serial console | M | Browser/API serial console works for Linux recovery |
| R3.7 | Cloud-init/Sysprep | M | Automated first boot for Linux (cloud-init) and Windows (Sysprep/answer file) |
| R3.8 | Templates and clones | M | Golden-image templates and fast VM clones, including disk clone |
| R3.9 | Resize and hotplug | S | CPU/RAM resize; disk/NIC hot-add/remove without downtime |
| R3.10 | VM snapshots | M | Crash-consistent and memory snapshots; rollback; snapshot management |
| R3.11 | Disk hot-add/remove | S | Add/remove data disks on a running VM |
| R3.12 | NIC hot-add/remove | S | Add/remove networks on a running VM |
| R3.13 | Resource controls | S | CPU/memory reservations, limits, shares; per-VM storage/network QoS |
| R3.14 | Affinity/anti-affinity | S | Placement rules for HA pairs and licensing constraints |
| R3.15 | Guest watchdog | C | Guest OS watchdog/auto-restart integration |
| R3.16 | Nested virtualization | C | Nested KVM/Hyper-V where required |
| R3.17 | Guest compatibility matrix | M | Published, tested guest OS matrix with known issues |

### R4 — Storage

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R4.1 | Local storage | M | Local file/qcow2/raw and LVM/block, thin-provisioned |
| R4.2 | Shared block/file storage | M | NFS/SAN/iSCSI shared datastore usable by multiple hosts |
| R4.3 | vSAN-like distributed storage | S | Hyperconverged/replicated storage if no external SAN/NAS |
| R4.4 | Thin provisioning | M | Overcommit with monitoring and safe growth |
| R4.5 | Storage snapshots | M | Volume snapshots with restore and delete |
| R4.6 | Storage clones | M | Fast clones for templates and test/dev |
| R4.7 | Online volume resize | S | Grow volumes without downtime |
| R4.8 | Storage QoS | S | IOPS/bandwidth limits per VM/volume |
| R4.9 | Encryption at rest | S | Volume-level encryption with key management |
| R4.10 | Storage migration | M | Move VM disks between hosts/datastores with controlled downtime |
| R4.11 | Capacity management | S | Capacity reporting, alerts, forecasting |
| R4.12 | TRIM/discard | C | Thin reclaim for SSD/NVMe |
| R4.13 | Multipath/failover | S | Multipath SAN/iSCSI with path failover |
| R4.14 | Backup integration | M | CBT/VSS or vendor API for image-level backup |

### R5 — Networking

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R5.1 | Bridged networking | M | VM NIC bridged to physical LAN with expected throughput |
| R5.2 | VLAN 802.1Q | M | Tagged/trunked VLANs per VM NIC; integration with existing switch config |
| R5.3 | Multiple networks per VM | M | Multiple NICs on different subnets/VLANs |
| R5.4 | Routing between networks | S | Controlled routing/firewalling between segments |
| R5.5 | NAT/overlay | S | NAT and overlay for isolated/tenant networks |
| R5.6 | DHCP/DNS | M | Integrated or external DHCP/DNS with reservations |
| R5.7 | Firewall/security groups | M | Per-VM/per-network policy, stateful, auditable |
| R5.8 | Public IP/load balancing | S | Ingress/public exposure and basic LB |
| R5.9 | IPv6 | S | Dual-stack tenant networking |
| R5.10 | SR-IOV/DPDK | C | High-performance networking for NFV/latency-sensitive workloads |
| R5.11 | Port mirroring/capture | C | Traffic capture for troubleshooting/IDS |
| R5.12 | MTU/jumbo frames | S | Jumbo frames end-to-end, including overlay |
| R5.13 | MAC/IP management | M | Stable MACs, IP reservations, conflict detection |
| R5.14 | Network HA | S | Redundant uplinks/bridges without VM downtime |

### R6 — Availability, backup, and DR

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R6.1 | Host HA/failover | M | Automatic VM restart on host failure within defined RTO |
| R6.2 | Live migration | M | Move running VMs between hosts with sub-second/seconds pause |
| R6.3 | DRS/placement | S | Automated initial placement and load balancing |
| R6.4 | Maintenance mode | M | Evacuate a host safely, patch, return to service |
| R6.5 | Native backup/restore | M | Image-level VM backup, restore, retention, verification |
| R6.6 | Replication | S | Async/sync replication to a second site/host |
| R6.7 | Site recovery orchestration | S | Runbook-driven failover/failback with validation |
| R6.8 | RPO/RTO validation | M | Tested restore and failover meeting business targets |
| R6.9 | Rolling upgrades | S | Upgrade hosts/control plane without full outage |
| R6.10 | Control-plane HA | M | No single point of failure for management plane |
| R6.11 | Power-failure recovery | S | Clean restart and state reconciliation after outage |

### R7 — Operations and management

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R7.1 | Web UI | M | Day-2 operations, inventory, console, tasks, alerts |
| R7.2 | REST API | M | Complete, versioned API for automation |
| R7.3 | CLI | S | Scriptable CLI for operators |
| R7.4 | RBAC | M | Least-privilege roles for admin/operator/viewer |
| R7.5 | Directory auth and MFA | M | AD/LDAP/OIDC SSO; MFA for privileged access |
| R7.6 | Multi-tenancy/projects | S | Project/tenant separation for teams or customers |
| R7.7 | Quotas | S | Per-user/project CPU/memory/storage quotas |
| R7.8 | Audit log | M | Tamper-evident record of all mutations and access |
| R7.9 | Metrics/monitoring | M | Prometheus/other integration; host and VM metrics |
| R7.10 | Alerting | M | Actionable alerts with routing and runbooks |
| R7.11 | Log management | S | Syslog/central log forwarding, retention |
| R7.12 | SNMP | C | SNMP traps/polling for existing NMS |
| R7.13 | Inventory/reporting | S | Asset, capacity, and compliance reports |
| R7.14 | Automation/IaC | S | Terraform/Ansible or equivalent providers |
| R7.15 | Config backup/restore | M | Management DB/config backup and tested restore |
| R7.16 | Upgrade/patch management | M | Supported upgrade path, rollback, maintenance windows |
| R7.17 | Capacity planning | S | Trend/forecast and what-if placement |
| R7.18 | API versioning | S | Stable contracts and deprecation policy |

### R8 — Security and compliance

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R8.1 | Authentication | M | Strong auth, session management, lockout, MFA/SSO |
| R8.2 | Authorization | M | Least privilege, separation of duties |
| R8.3 | Encryption in transit | M | TLS everywhere; no plaintext management/console |
| R8.4 | Encryption at rest | S | VM disk/volume encryption with key management |
| R8.5 | Network isolation | M | Tenant/segment isolation, no cross-VM leakage |
| R8.6 | Secure Boot/vTPM | S | Measured boot and TPM-backed disk encryption |
| R8.7 | Audit integrity | M | Complete, tamper-evident audit trail |
| R8.8 | CVE/patch process | M | Coordinated disclosure, advisories, supported-version policy |
| R8.9 | Hardening benchmarks | S | CIS-style hardening guidance and evidence |
| R8.10 | Compliance certifications | S | SOC2/ISO 27001/PCI where required |
| R8.11 | Pen test/disclosure | S | Independent testing or public security report |
| R8.12 | Secrets management | S | External KMS/Vault integration |
| R8.13 | Host/guest isolation | M | Strong hypervisor isolation; no shared service accounts |

### R9 — Migration and interoperability

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R9.1 | VMware VM import | M | Import OVA/OVF/VMDK directly, or a supported conversion tool |
| R9.2 | Guest conversion/driver injection | M | Automated virtio driver injection and boot repair |
| R9.3 | IP/DNS preservation | M | Preserve IPs, MACs, DNS, and AD membership across cutover |
| R9.4 | Cutover with rollback | M | Per-VM cutover with tested rollback to VMware |
| R9.5 | Coexistence with vSphere | M | Run both platforms during migration; shared network/storage where possible |
| R9.6 | Backup vendor support | M | Veeam/Commvault/Rubrik or equivalent image-level support |
| R9.7 | Monitoring/ITSM integration | S | Existing monitoring, ticketing, SIEM integration |
| R9.8 | Directory/SSO integration | M | AD/LDAP/OIDC for users and groups |
| R9.9 | IaC/API compatibility | S | Terraform/Ansible/API automation |
| R9.10 | Storage data migration | S | Migrate VMDK/RDM data to the new storage with integrity checks |

### R10 — Support, ecosystem, and maturity

| ID | Requirement | Pri | Acceptance criterion |
|---|---|---|---|
| R10.1 | Production release status | M | Stable GA release, not a preview/RC |
| R10.2 | Field evidence/reference customers | M | Completed field qualification and reference deployments |
| R10.3 | Support matrix | M | Current version support matrix, not a superseded RC |
| R10.4 | Commercial support/SLA | M | Purchasable support with defined SLA |
| R10.5 | Partner ecosystem | S | Integrators, backup/DR, hardware, monitoring partners |
| R10.6 | Training/certification | S | Structured training and certification |
| R10.7 | Hardware compatibility list | S | Tested servers/NICs/storage |
| R10.8 | Roadmap predictability | S | Public, credible roadmap and release cadence |
| R10.9 | Community health | S | Active maintainers, responsive issues, governance |
| R10.10 | Defect/security history | M | Stable release history without repeated blocker-class regressions |

---

## 5. Compatibility assessment

Status is for the **baseline SMB production replacement**. Notes explain the smaller-profile exceptions.

### 5.1 R1 — Business and commercial

| ID | CHV status | Evidence and notes |
|---|---|---|
| R1.1 | ✅ Met | Apache-2.0; no per-core/per-socket fee. Strongest CHV advantage. |
| R1.2 | ❌ Gap | No commercial support/SLA found in the repository; community governance. `SECURITY.md` covers vulnerability response, not product support. |
| R1.3 | 🟡 Partial | Active repo, ADRs, governance; but Technical Preview and major roadmap items (multi-host, backup, HA) are design-only or absent. |
| R1.4 | 🟡 Partial | Good engineering docs and runbooks; no training/certification; requires Linux/KVM depth that a generalist SMB team may lack. |
| R1.5 | 🟡 Partial | License savings are real but offset by missing HA/backup tooling, migration labor, and operational risk. See §9. |
| R1.6 | 🟡 Partial | Open source and qcow2/raw images are portable; but CHV-specific API/state and no VMware compatibility mean a future exit is another migration. |
| R1.7 | ✅ Met | Apache-2.0 is clear; no indemnity or commercial terms, which some SMBs require. |

### 5.2 R2 — Platform and scale

| ID | CHV status | Evidence and notes |
|---|---|---|
| R2.1 | 🟡 Partial | Ubuntu 24.04 amd64 qualified; Ubuntu 22.04 build-supported; `.rpm` built but not exercised; arm64 unsupported; no HCL. `README.md` scope table; `docs/DEPLOYMENT-ARCHITECTURE.md` §7. |
| R2.2 | ❌ Gap | Single host only. Control plane→agent is a Unix-socket path; agent has no TCP gRPC listener; ADR-029 not implemented. `docs/DEPLOYMENT-ARCHITECTURE.md` §3.3. |
| R2.3 | ❌ Gap | No concurrency/density/throughput claim; field profile is 3–5 VMs on one host. A 40-VM/3-host estate is far outside qualified evidence. |
| R2.4 | 🟡 Partial | KVM, hugepages exposed in hypervisor settings; NUMA/CPU masking not a product surface. |
| R2.5 | ❌ Gap | No product-level VFIO/GPU passthrough; Cloud Hypervisor supports it upstream, but CHV does not expose it. |
| R2.6 | ❌ Gap | arm64 not a support claim. |
| R2.7 | ➖ N/A | Not relevant to the baseline. |

### 5.3 R3 — Compute and guest OS

| ID | CHV status | Evidence and notes |
|---|---|---|
| R3.1 | ✅ Met | Lifecycle is the most mature area; qualified on single-host KVM. `docs/DEPLOYMENT-ARCHITECTURE.md` §7. |
| R3.2 | ✅ Met | Linux cloud-image-first; cloud-init seed disk; serial console. |
| R3.3 | 🟡 Partial | Firmware boot is "the path for Windows" (ADR-022), but Windows is not qualified; no virtio-win/guest-tools integration; monitor agent explicitly does not claim Windows. Treat as unsupported for production. |
| R3.4 | 🟡 Partial | Firmware/UEFI-style boot exists; Secure Boot for direct kernel is a non-goal; no vTPM product surface. BitLocker/Windows 11 requirements unmet. |
| R3.5 | ❌ Gap | Serial console only; no VNC/SPICE/graphical console. Windows install/recovery and many appliance installers require graphics. |
| R3.6 | ✅ Met | Browser serial console is qualified and proxied through the BFF/edge. |
| R3.7 | 🟡 Partial | cloud-init is supported; no native Sysprep/answer-file workflow. |
| R3.8 | 🟡 Partial | VM templates are profiles (image + CPU/RAM + cloud-init), and `clone_vm_template` creates from an image; there is no disk-level linked clone because volume clone is rejected in core-managed mode. |
| R3.9 | ❌ Gap | In the shipped core-managed authority, the Core executor returns `Unsupported` for `UpdateVm`; legacy resize is refused at generations ≥ 2; no CPU/memory hotplug. `docs/specs/ops/mode-feature-matrix.md`. |
| R3.10 | ❌ Gap | **Historical (2026-12-08); superseded in part.** At assessment time the volume snapshot family was described as rejected at accept time on core-managed nodes (HTTP 400) with `Unimplemented` dispatch. On post-rc.23 `main`, snapshot-create and clone use the E04 Core-journaled stopped-volume path, and delete-snapshot, restore, create, and resize have local-only Core qualification; non-local/attached/export-linked cases remain refused on core-managed nodes. VM snapshot restore (row 4) also has a narrow post-rc.23 stopped-VM Core-managed artifact qualification (positive matching `expected_generation`, structural/config validation only, UI Core-managed restore fails closed without it); broader cases remain unqualified and no VM memory snapshots are claimed. `crates/chv-controlplane-service/src/lifecycle.rs`. |
| R3.11 | ❌ Gap | `AttachVolume` is `Unsupported` in the Core executor; legacy attach is gated. |
| R3.12 | ❌ Gap | `AttachNetwork` is `Unsupported` in the Core executor. |
| R3.13 | ❌ Gap | No per-VM CPU/memory reservations/shares or storage/network QoS; per-user quotas exist but are not VM resource controls. |
| R3.14 | ❌ Gap | No affinity/anti-affinity/DRS. |
| R3.15 | ❌ Gap | No guest watchdog product surface. |
| R3.16 | ❓ Unverified | Nested virtualization appears in Cloud Hypervisor evidence but is not a CHV support claim. |
| R3.17 | ❌ Gap | No published Windows/guest compatibility matrix; Linux cloud images are the de facto profile. |

### 5.4 R4 — Storage

| ID | CHV status | Evidence and notes |
|---|---|---|
| R4.1 | ✅ Met | Local raw/qcow2 and LVM are the qualified storage paths. |
| R4.2 | ❌ Gap | NFS-backed tenant disks are explicitly deferred; iSCSI/Ceph are coded but unqualified, and both refuse `destroy()`. No supported shared datastore for a multi-host SMB. `docs/specs/adr/004-storage-datapath.md`; `crates/chv-stord-backends/src/iscsi.rs:723`, `ceph.rs:491`. |
| R4.3 | ❌ Gap | No vSAN-like distributed storage; Volvisor is design-only. |
| R4.4 | ✅ Met | qcow2 is thin-provisioned; LVM can be thin. |
| R4.5 | ❌ Gap | Volume snapshots rejected in core-managed mode; no VM snapshots. |
| R4.6 | ❌ Gap | Volume clone rejected in core-managed mode; template instantiation is image-based, not a disk clone. |
| R4.7 | ❌ Gap | No supported online volume resize in the default authority mode. |
| R4.8 | ❌ Gap | No per-volume IOPS/bandwidth QoS. |
| R4.9 | ❌ Gap | Only credentials/S3 secrets are encrypted; no VM volume encryption. |
| R4.10 | 🟡 Partial | The stord↔stord disk-transfer primitive is qualified for a quiescent source, but cross-host migration is unreachable and pause-first is the only mode. |
| R4.11 | 🟡 Partial | Volume inventory and metrics exist; no forecasting/capacity planner. |
| R4.12 | ❓ Unverified | TRIM/discard behavior is not a documented product claim. |
| R4.13 | ❌ Gap | iSCSI multipath/failover is unqualified. |
| R4.14 | ❌ Gap | No CBT/VSS or backup vendor API integration. |

### 5.5 R5 — Networking

| ID | CHV status | Evidence and notes |
|---|---|---|
| R5.1 | ✅ Met | Linux bridge + tap + network namespaces; single-host qualified. |
| R5.2 | ❌ Gap | VLAN tagging does not exist at any layer; `vlan_id` is always `None`; #517 tracks it. This is a hard blocker for most SMB LANs. |
| R5.3 | ✅ Met | Multiple networks/NICs per VM are modeled. |
| R5.4 | 🟡 Partial | Routed/NAT flows are managed by `chv-nwd`; no full routing/VRF feature set. |
| R5.5 | 🟡 Partial | NAT yes; VXLAN/WireGuard fabric is design-only and fails closed. |
| R5.6 | ✅ Met | dnsmasq DHCP/DNS with reservations, persistence, and detach cleanup. |
| R5.7 | ✅ Met | nftables policy per network, live update, DP4 baseline for empty rulesets; IPv4 only. |
| R5.8 | 🟡 Partial | "Basic public exposure/LB functions" in the nwd spec; not a mature ingress/LB product. |
| R5.9 | ❌ Gap | Tenant firewall rendering rejects IPv6 CIDRs; IPv6 appears only in underlay/enrollment address handling. |
| R5.10 | ❌ Gap | No SR-IOV/DPDK product surface. |
| R5.11 | ❌ Gap | No port mirroring/traffic capture feature. |
| R5.12 | 🟡 Partial | MTU checks exist in fabric planning; jumbo-frame support is not a broad claim. |
| R5.13 | ✅ Met | MAC handling and DHCP reservations are implemented. |
| R5.14 | ❌ Gap | No network HA/bonding product surface. |

### 5.6 R6 — Availability, backup, and DR

| ID | CHV status | Evidence and notes |
|---|---|---|
| R6.1 | ❌ Gap | No host HA/failover; ADR-011 rejects control-plane HA; no automatic VM restart. |
| R6.2 | ❌ Gap | Pause-first stop-the-world only; live/concurrent-write migration is rejected; multi-host dispatch absent. `docs/specs/component/live-migration-spec.md`. |
| R6.3 | ❌ Gap | No DRS/placement engine beyond basic node assignment. |
| R6.4 | 🟡 Partial | Drain/maintenance state machine exists, but drain evacuation is code-supported and unqualified; core-managed drain blocks until the control plane re-homes VMs, which multi-host cannot do. |
| R6.5 | ❌ Gap | Hard-fenced `501 NOT_IMPLEMENTED`; no tenant-data backup/restore. |
| R6.6 | ❌ Gap | No replication. |
| R6.7 | ❌ Gap | Runbooks only; no orchestrated site recovery. |
| R6.8 | ❌ Gap | RPO/RTO cannot be met or validated without backup/HA. |
| R6.9 | ❌ Gap | No rolling upgrade; package upgrade is forward-only and single-host downtime. |
| R6.10 | ❌ Gap | Single control-plane process, SQLite single-writer; explicitly no leader election/replication. |
| R6.11 | 🟡 Partial | Journal/reconcile supports restart recovery; not an HA/power-failure guarantee. |

### 5.7 R7 — Operations and management

| ID | CHV status | Evidence and notes |
|---|---|---|
| R7.1 | ✅ Met | SvelteKit UI for inventory, VM lifecycle, console, tasks, events, alerts; not e2e-qualified in prompt-04 but container-smoke-tested. |
| R7.2 | ✅ Met | Versioned BFF `/v1` REST API plus internal gRPC; build handshake added (#856). |
| R7.3 | ✅ Met | `chvctl` covers VM/volume/network/node/migration/user operations. |
| R7.4 | ✅ Met | admin/operator/viewer RBAC on BFF routes. |
| R7.5 | ❌ Gap | No AD/LDAP/OIDC/SAML/MFA; local users only. |
| R7.6 | 🟡 Partial | User ownership and quotas; no project/tenant model or self-service multi-tenancy. |
| R7.7 | ✅ Met | Per-user CPU/memory/storage quotas with transactional enforcement. |
| R7.8 | 🟡 Partial | Audit log exists with outbox adoption, but a crash window remains on many paths, and coverage is incomplete. |
| R7.9 | ✅ Met | Prometheus metrics for control plane, agent, stord, nwd; SLIs/SLOs documented. |
| R7.10 | 🟡 Partial | Prometheus alerting and native monitoring design; native monitoring is code-supported/unqualified. |
| R7.11 | 🟡 Partial | journald logs; no built-in syslog forwarding/retention product. |
| R7.12 | ❌ Gap | No SNMP agent/traps. |
| R7.13 | 🟡 Partial | Inventory/API; no reporting/compliance export. |
| R7.14 | ❌ Gap | No Terraform/Ansible providers; API/CLI only. |
| R7.15 | ✅ Met | SQLite online backup, pre-migration backups, documented restore. |
| R7.16 | 🟡 Partial | Package upgrade CI-verified; no rolling upgrade; downgrade unsupported; single-host outage. |
| R7.17 | 🟡 Partial | Metrics/inventory; no forecasting. |
| R7.18 | ✅ Met | `/v1` versioning, additive/breaking policy, client build handshake. |

### 5.8 R8 — Security and compliance

| ID | CHV status | Evidence and notes |
|---|---|---|
| R8.1 | 🟡 Partial | Local users, JWT sessions, forced admin password rotation; no MFA/SSO. |
| R8.2 | ✅ Met | RBAC and route-level authorization. |
| R8.3 | 🟡 Partial | mTLS for internal gRPC; the nginx edge is HTTP `:80` by default (TLS is a recommendation, not default, D7). |
| R8.4 | ❌ Gap | No VM disk/volume encryption; only credential encryption at rest. |
| R8.5 | 🟡 Partial | Per-network namespaces and nftables isolation; no VLAN, single host. |
| R8.6 | ❌ Gap | No Secure Boot/vTPM product surface. |
| R8.7 | 🟡 Partial | Audit log with transactional outbox on adopted paths; remaining crash window `#706`. |
| R8.8 | ✅ Met | `SECURITY.md` disclosure process, CVSS-aligned severity, advisories, supported-version policy. |
| R8.9 | 🟡 Partial | systemd sandboxing and service isolation; `chv-agent` and `chv-stord` still share the `chv` user (`#700`). |
| R8.10 | ❌ Gap | No SOC2/ISO/PCI certification claims. |
| R8.11 | 🟡 Partial | Security policy and disclosure; no public independent pen-test report. |
| R8.12 | 🟡 Partial | Local encryption key file; no external KMS/Vault integration. |
| R8.13 | 🟡 Partial | KVM isolation is sound, but shared service UID and audit gaps weaken the operational boundary. |

### 5.9 R9 — Migration and interoperability

| ID | CHV status | Evidence and notes |
|---|---|---|
| R9.1 | ❌ Gap | No OVA/OVF/VMDK import. `vm import` validates qcow2 magic and rejects non-qcow2; `image import` supports qcow2/raw only. `crates/chv-webui-bff/src/handlers/imports.rs:79`. |
| R9.2 | ❌ Gap | No conversion tool or virtio driver injection; operator must use `qemu-img` and manually repair boot/drivers. |
| R9.3 | ❌ Gap | No automated IP/MAC/DNS/AD preservation; manual guest reconfiguration. |
| R9.4 | 🟡 Partial | Manual per-VM cutover is possible (keep source powered off); no orchestrated cutover/rollback. |
| R9.5 | ❌ Gap | No cluster coexistence/integration with vSphere; standalone platform. |
| R9.6 | ❌ Gap | No Veeam/Commvault/Rubrik image-level integration; only in-guest agents or array-level tools. |
| R9.7 | 🟡 Partial | Prometheus and webhooks/alerting; no ServiceNow/SIEM connectors. |
| R9.8 | ❌ Gap | No AD/LDAP/OIDC integration. |
| R9.9 | ❌ Gap | No Terraform/Ansible providers. |
| R9.10 | 🟡 Partial | Manual disk copy/`qemu-img`; no supported VMDK/RDM migration path. |

### 5.10 R10 — Support, ecosystem, and maturity

| ID | CHV status | Evidence and notes |
|---|---|---|
| R10.1 | ❌ Gap | Technical Preview; stable `v0.4.0` not tagged; current rc.17 is unqualified. |
| R10.2 | ❌ Gap | No completed Stage C field window or reference customers. |
| R10.3 | ❌ Gap | Last published support matrix is rc.8; it does not cover rc.9–rc.17. |
| R10.4 | ❌ Gap | No commercial support/SLA offering found. |
| R10.5 | ❌ Gap | No integrator/backup/hardware partner ecosystem. |
| R10.6 | ❌ Gap | No training or certification program. |
| R10.7 | ❌ Gap | No HCL. |
| R10.8 | 🟡 Partial | Public ADRs/plans and active development; cadence is rapid RC churn. |
| R10.9 | 🟡 Partial | Active maintainers and governance; small community relative to incumbents. |
| R10.10 | ❌ Gap | RC history includes repeated blocker-class defects (rc.2 data loss, rc.6 clean-install failures, rc.7 B8/B9, rc.9 clean-install, rc.10 #798). Fixed, but the pattern is not a stable-production signal. |

### 5.11 Status counts

| Status | Count | Share |
|---|---|---|
| ✅ Met | 22 | 18.2% |
| 🟡 Partial | 38 | 31.4% |
| ❌ Gap | 58 | 47.9% |
| ❓ Unverified | 2 | 1.7% |
| ➖ N/A | 1 | 0.8% |
| **Total** | **121** | **100%** |

---

## 6. Must-have gate scorecard

These are the **non-negotiable** gates for the baseline SMB production replacement. A single failure is usually enough to disqualify a platform; CHV fails 14 of 18.

| # | Gate | Result | Why |
|---|---|---|---|
| G1 | Multi-host cluster (≥2 hosts) | ❌ FAIL | Control plane uses a local Unix socket; no agent TCP listener; ADR-029 design-only |
| G2 | Host HA/failover | ❌ FAIL | No HA; ADR-011 rejects control-plane HA; no automatic restart |
| G3 | Live migration | ❌ FAIL | Pause-first only; cross-host migration unreachable |
| G4 | Native backup/restore | ❌ FAIL | `501 NOT_IMPLEMENTED`; no tenant-data engine |
| G5 | Snapshots/clones | ❌ FAIL | Rejected on core-managed nodes; no VM snapshots |
| G6 | Shared storage (NFS/SAN) | ❌ FAIL | NFS deferred; iSCSI/Ceph unqualified and `destroy()` unimplemented |
| G7 | VLAN/802.1Q networking | ❌ FAIL | No VLAN tagging at any layer (#517) |
| G8 | Windows guest support | ❌ FAIL | Firmware boot possible but unqualified; no virtio-win/guest tools; no graphics console |
| G9 | VMware import (OVA/VMDK) | ❌ FAIL | qcow2-only import; no V2V tooling |
| G10 | Directory auth + MFA | ❌ FAIL | Local users only; no AD/LDAP/OIDC/MFA |
| G11 | Commercial support/SLA | ❌ FAIL | No support offering in the repository |
| G12 | Stable GA + field evidence | ❌ FAIL | Technical Preview; no stable 0.4.0; no completed field window |
| G13 | Scale evidence (~40–100 VMs) | ❌ FAIL | No scale claims; field profile 3–5 VMs |
| G14 | Backup vendor integration (Veeam etc.) | ❌ FAIL | No CBT/VSS/vendor API |
| G15 | Linux VM lifecycle | ✅ PASS | Qualified single-host lifecycle |
| G16 | Serial console | ✅ PASS | Qualified browser serial console |
| G17 | REST API + CLI + UI | ✅ PASS | Versioned API, CLI, Web UI |
| G18 | Local storage + cloud-init/templates | ✅ PASS | Local file/LVM, cloud-init, image-based templates |

**Gate result: 4 / 18 pass.** The four passes are real strengths, but they do not offset the fourteen failures for a production SMB replacement.

---

## 7. VMware-to-CHV feature mapping

| VMware capability | SMB reliance | CHV equivalent | Status |
|---|---|---|---|
| vCenter single pane | High | CHV Web UI/API, single host only | 🟡 Partial |
| ESXi hypervisor | High | Cloud Hypervisor on KVM | ✅ Met (single host) |
| vMotion (live migration) | High | Pause-first stop-the-world; multi-host unsupported | ❌ Gap |
| vSphere HA | High | None | ❌ Gap |
| DRS | Medium | None | ❌ Gap |
| vSphere Replication / SRM | Medium | None; runbooks only | ❌ Gap |
| Veeam/Commvault image backup | High | None; `501`; in-guest agents only | ❌ Gap |
| VM snapshots (incl. memory) | High | None in core-managed; no memory snapshots | ❌ Gap |
| Linked clones / Instant Clone | Medium | Image-based templates only; no disk clone | 🟡 Partial |
| vSAN / VMFS / NFS datastore | High | Local file/LVM only; NFS deferred; iSCSI/Ceph unqualified | ❌ Gap |
| Standard/Distributed vSwitch | High | Linux bridge + nftables + dnsmasq | 🟡 Partial |
| VLAN tagging/trunking | High | None (#517) | ❌ Gap |
| NSX / micro-segmentation | Medium | Per-network nftables; no overlay in supported envelope | 🟡 Partial |
| vTPM / Secure Boot | Medium | No vTPM; Secure Boot non-goal for direct kernel | ❌ Gap |
| VNC/Web console | High | Serial console only | ❌ Gap |
| Windows guest + VMware Tools | High | Firmware boot possible; no virtio-win/guest tools; unqualified | 🟡 Partial |
| VMware Converter / HCX | High | None | ❌ Gap |
| vRealize/Aria operations | Medium | Prometheus metrics, basic alerts | 🟡 Partial |
| vCenter SSO / AD | High | Local RBAC only | ❌ Gap |
| vSphere Update Manager | Medium | Package upgrade, no rolling upgrade | 🟡 Partial |
| Resource pools / limits | Medium | Per-user quotas; no per-VM resource controls | ❌ Gap |
| Affinity rules | Medium | None | ❌ Gap |
| GPU/PCI passthrough | Low–Medium | Not exposed | ❌ Gap |
| Nested virtualization | Low | Unverified | ❓ Unknown |
| SNMP monitoring | Low–Medium | None | ❌ Gap |
| Terraform/Ansible | Medium | None | ❌ Gap |
| Kubernetes/CNI coexistence | Low | None claimed | ❌ Gap |

---

## 8. Deep-dive findings

### 8.1 Multi-host and HA

The decisive architectural constraint is explicit in `docs/DEPLOYMENT-ARCHITECTURE.md` §3.3: the control plane resolves an `agent_socket_pattern` to a filesystem path and connects with `UnixStream::connect`; the agent serves gRPC from a `UnixListener` and has **no TCP gRPC listener**. ADR-029 specifies an opt-in TCP listener with mTLS, split node identities, and learned endpoints, but its status is **Accepted — implementation not started**. There is no P1 gate evidence, and the docs repeatedly state that no multi-host claim may be made.

Consequences:

- A 2–4 host cluster cannot be formed on a supported path.
- Node enrollment, inventory, and console routing code exist but do not make remote dispatch work.
- Drain/maintenance is code-supported but unqualified; in core-managed mode it blocks `Draining → Maintenance` until the control plane re-homes VMs, which it cannot do across hosts.
- HA is explicitly rejected by ADR-011 (one control-plane process, SQLite single-writer, no leader election or replication).

This is not a missing checkbox; it is a missing distributed systems layer. Adding it requires the ADR-029 transport, split identities, endpoint discovery, migration orchestration, and multi-host qualification evidence.

### 8.2 Live migration

The migration spec is unusually candid:

- **Claimed:** quiescent-volume migration with a paused source.
- **Not claimed:** concurrent-write ("live") migration (#394).
- The source dirty bitmap only observes stord-mediated writes, so it is effectively all-zero on a real source; there is no post-pause sweep. A concurrent write causes a finalize digest failure rather than silent loss, but the mode is not live.
- The user-facing API, `chvctl`, and UI require `pause_first=true` and reject the live path before dispatch.

Even if multi-host were available, the VM would pause for the full disk + memory transfer. For a 100 GB disk over 1 Gbps, the documented pre-copy timeout alone is ~100 minutes. That is not a vMotion replacement; it is a maintenance-window evacuation.

### 8.3 Backup and DR

The backup surface is hard-fenced, not merely unfinished:

- `BACKUP_NOT_IMPLEMENTED` is returned by BFF handlers.
- `execute_job` marks every job failed with "backup/restore is not implemented in this release (hard-fenced, #654)".
- The shipper retains only `delete`.
- The WebUI exposes no backup navigation.
- `docs/OPERATIONS.md` scopes backup to the **control-plane SQLite database only** and states tenant-data protection is the operator's responsibility.

For an SMB, this means: no image-level VM backup, no CBT, no restore validation, no retention, no immutability, no air-gap. In-guest backup agents (Veeam Agent, restic, etc.) can work, but they are a different operating model: per-guest credentials, guest-level quiescing, no VM-level restore, and no support from CHV. Array snapshots are possible only if the storage is external and the operator manages them outside CHV — and shared storage is not a supported CHV profile.

### 8.4 Snapshots and clones

**Historical assessment (2026-12-08); superseded in part.** At that time the report described the volume snapshot family (snapshot/restore/delete-snapshot/clone) as **rejected at accept time** with HTTP 400 before journaling (`crates/chv-controlplane-service/src/lifecycle.rs:388-441`). Post-rc.23 `main` routes snapshot-create/clone through the Core-journaled stopped-volume E04 path, and adds local detached raw qualification for delete-snapshot, restore (row 3), create, and resize; non-local/attached/export-linked cases stay legacy-only and refused on core-managed nodes. VM snapshot restore (row 4) adds a narrow stopped-VM Core-managed artifact qualification (`RestoreSnapshot`, positive matching `expected_generation`, structural/config validation only, durable restore markers; read-only VM `desired_generation` is exposed and the UI sends it or fails closed when missing/zero/invalid) but broader snapshot-restore cases remain unqualified. There are still no VM memory snapshots and no qualified running-VM memory rollback. Current boundaries are authoritative in `docs/specs/ops/mode-feature-matrix.md` and `docs/specs/ops/legacy-authority-retirement.md`.

Implication: the standard SMB patch workflow ("snapshot, patch, roll back if needed") still lacks a qualified running/customized-VM rollback path in core-managed mode — stopped-volume snapshot/clone are Core-journaled but unqualified, stopped-VM snapshot restore is narrowly qualified only under row 4, and no VM memory snapshot or qualified running-VM rollback exists. Maintenance must rely on external backups (which CHV does not provide) or application-level rollback. Template instantiation is image-based and can help with stateless workloads, but it is not a snapshot/clone of a running or customized VM.

### 8.5 Storage

The qualified storage envelope is **local file + LVM** only. NFS-backed tenant disks are explicitly deferred in ADR-004. iSCSI and Ceph adapters exist but are unqualified, and `destroy()` deliberately refuses (`iscsi.rs:723`, `ceph.rs:491`), so they are not production adapters. Volvisor is the selected future storage authority but is design-only.

Consequences for an SMB:

- No supported shared datastore → no HA, no migration, no multi-host.
- No vSAN-like HCI.
- No storage snapshots/clones in core-managed.
- No volume encryption, QoS, or multipath.
- Capacity management is inventory/metrics, not forecasting.

### 8.6 Networking and VLANs

CHV's network model is single-host bridge + tap + network namespace + nftables + dnsmasq. It supports multiple networks, NAT, DHCP/DNS reservations, and per-network firewall policy. It does **not** support VLAN tagging at any layer; the `vlan_id` field is always `None`, and the CLI deliberately has no `--vlan` flag (#517). Tenant firewall rendering is IPv4-only and rejects IPv6 CIDRs.

For an SMB with existing 802.1Q trunking, this is a hard integration problem. Workarounds:

- Put each VLAN on a separate physical NIC/bridge (does not scale; consumes switch ports).
- Use an external router/firewall for segmentation and give CHV one flat network (loses per-VLAN isolation inside CHV).
- Run CHV in a lab/edge segment only.

None of these is a vSphere Distributed Switch replacement.

### 8.7 Windows, graphics, and guest tools

Windows is not a supported guest profile. ADR-022 says firmware boot remains the path for Windows and for OSes that need a normal boot chain, but the product is cloud-image-first and Linux-first. There is:

- no Windows compatibility matrix,
- no virtio-win driver injection or guest-tools package,
- no Sysprep/answer-file workflow,
- no graphical console (serial only),
- no Secure Boot/vTPM,
- no Windows support in the optional monitor agent (explicitly "Do not claim Windows support").

A Windows Server VM can likely be made to boot with enough manual work (firmware boot, virtio drivers, serial console for recovery), but it is unqualified, unsupported, and operationally fragile. For a 30% Windows estate, this alone is a disqualifier.

### 8.8 VMware import and V2V

There is no VMware import. `vm import` accepts a qcow2 file and validates the qcow2 magic; non-qcow2 is rejected with a 400 (`imports.rs:79`). `image import` supports qcow2/raw from a URL. There is no OVA/OVF/VMDK path, no guest conversion, no driver injection, no IP/DNS preservation, and no cutover orchestration.

A real migration would be:

1. `qemu-img convert -f vmdk -O qcow2` per disk.
2. Rebuild the VM definition (CPU/RAM/NIC/disk) in CHV.
3. For Linux: fix initramfs/GRUB for virtio, NIC naming, fstab, cloud-init/network.
4. For Windows: inject virtio storage/NIC drivers offline, fix boot, reactivate, reconfigure network.
5. Re-IP/re-DNS, rejoin AD, validate, cut over, keep the source for rollback.

That is a manual, per-VM project with meaningful downtime. It is feasible for 5–10 VMs; it is a multi-week risk for 40 VMs with Windows and line-of-business apps.

### 8.9 Security and identity

Strengths: mTLS for control-plane↔agent and storage migration, RBAC, audit log, credential encryption, systemd sandboxing, CVE disclosure process.

Gaps that matter to an SMB:

- No AD/LDAP/OIDC/SAML and no MFA; local users only.
- Edge is HTTP `:80` by default; TLS is recommended, not default (D7).
- `chv-agent` and `chv-stord` share the `chv` user (#700), so a compromised stord can read agent Core state and the agent socket.
- Audit crash window remains on many mutation paths (#706); outbox adoption is partial.
- No VM disk encryption; no Secure Boot/vTPM.
- One shared agent bearer token across agents; per-node tokens are future ADR-029 work.
- No SOC2/ISO/PCI certification.

For a regulated or security-conscious SMB, these are material.

### 8.10 Operations and upgrades

Strengths: Web UI, REST API, `chvctl`, Prometheus metrics, SLIs/SLOs, runbooks, SQLite backup/restore, package upgrade CI-verified.

Gaps:

- No rolling upgrade; package upgrade is forward-only, downgrade unsupported.
- Single-host upgrade means downtime; no HA maintenance mode.
- No SNMP, no built-in syslog forwarding, no Terraform/Ansible.
- Native monitoring/alerts are code-supported/unqualified.
- UI was not e2e-qualified in the production-readiness campaign.

### 8.11 Maturity and release evidence

The repository is candid to the point of being self-disqualifying for production:

- `README.md`: "Technical Preview"; stable `v0.3.0`; latest candidate `v0.4.0-rc.16` not qualified.
- `docs/release/current-status.md`: no stable `v0.4.0`; no completed Stage C field window; last support matrix is rc.8 and does not cover rc.9–rc.16.
- The assessed tree is `v0.4.0-rc.17` (tagged 2026-12-08), but the status page has not yet been updated for rc.17; either way, rc.17 is not a qualified stable release.
- RC history includes blocker-class defects: rc.2 data loss, rc.6 clean-install failures, rc.7 B8/B9, rc.9 clean-install, rc.10 #798 lifecycle divergence. These were fixed, but the pattern shows a product still stabilizing.
- The field profile is deliberately single-host, 3–5 VMs, disposable data, no migration/backup. Even a passing run would not establish multi-host, HA, backup, scale, Windows, or RPM support.

This is the single biggest non-technical risk: an SMB would be an early production adopter of a pre-GA platform with no vendor SLA.

### 8.12 Scale

There is no concurrency, density, throughput, or requests-per-second claim. The field profile is 3–5 VMs on one host. The control plane uses SQLite with a single writer. A 40-VM/3-host estate is not evidenced, and multi-host is unsupported regardless. Any claim that CHV can run an SMB estate at this scale would be extrapolation, not evidence.

---

## 9. Commercial and TCO analysis

### 9.1 What CHV saves

- **License cost:** Apache-2.0; no per-core/per-socket subscription. This is the strongest reason to consider CHV, especially after Broadcom's vSphere bundle changes.
- **No forced bundle:** no VCF/VVF-style packaging.
- **Source access:** auditability, customization, and no vendor lock-in at the license layer.

### 9.2 What CHV costs

| Cost bucket | VMware baseline | CHV implication |
|---|---|---|
| Hypervisor license | Per-core subscription | $0 license |
| Support | Included/vendor SLA | No commercial SLA; community or third-party |
| HA | vSphere HA included | Must design manual cold spare or third-party HA; not native |
| Live migration | vMotion included | Not available; maintenance windows |
| Backup | Veeam/Commvault integration | In-guest agents or external array tools; no CBT/image restore |
| Shared storage | VMFS/NFS/vSAN | Local only; external SAN/NAS integration unqualified |
| Networking | vDS/VLAN/NSX | Flat bridge/NAT; no VLAN; external segmentation |
| Migration labor | HCX/Converter | Manual qemu-img + driver repair per VM |
| Skills | VMware-certified staff | Linux/KVM/Cloud Hypervisor skills; training |
| Operations | Mature tooling | DIY monitoring/alerting/runbooks; smaller ecosystem |
| Risk | Vendor-backed | Early-adopter risk, no SLA, pre-GA release |

### 9.3 Illustrative 3-year view (qualitative)

For the baseline 3-host/40-VM SMB:

- **Year 1:** CHV license savings are real, but they are consumed by migration labor (40 VMs × 2–8 hours, plus Windows driver work), lab/pilot time, training, and the cost of replacing HA/backup with manual or third-party tooling. Risk-adjusted, CHV is unlikely to be cheaper in Year 1.
- **Years 2–3:** If the estate is stable and the team has built KVM/CHV competence, CHV can be cheaper on license. But the absence of HA/backup/SLA remains a recurring risk cost, and any major incident can erase the savings.
- **For a single-host lab/edge:** CHV can be dramatically cheaper, because the missing HA/backup/multi-host features are not required and the license saving is pure upside.

**Conclusion:** CHV's commercial advantage is strongest exactly where its feature gaps matter least (single-host, Linux, disposable/lab/edge). It is weakest where an SMB most needs a VMware replacement (multi-host, HA, backup, Windows, VLANs).

---

## 10. Risk register

| # | Risk | Likelihood | Impact | Mitigation / comment |
|---|---|---|---|---|
| 1 | Data loss because there is no native backup/restore | High | Critical | In-guest backup agents + external storage snapshots + tested restores; accept operational complexity |
| 2 | Prolonged outage because there is no HA | High | Critical | Cold spare + manual recovery; define RTO; accept downtime |
| 3 | Cannot build a 2–4 host cluster | Certain | Critical | Do not select for multi-host; wait for ADR-029 |
| 4 | Windows guests unstable/unsupported | High | High | Keep Windows on VMware/Hyper-V; pilot only non-production Windows |
| 5 | VLAN/network integration failure | High | High | One flat segment or external router; redesign network; may be unacceptable |
| 6 | Migration project overruns (manual V2V) | High | Medium–High | Phase by workload; start with Linux; budget per-VM time; keep source for rollback |
| 7 | Snapshot/rollback workflow missing | High | High | Maintenance windows + external backups; no in-place rollback |
| 8 | Pre-GA release instability | High | High | Pin a candidate, lab-test, avoid production until stable + field window |
| 9 | No vendor support/SLA | Certain | High | Third-party support or accept community-only; budget internal expertise |
| 10 | Security gaps (no MFA/AD, plaintext edge, shared UID) | Medium | High | Put behind TLS/reverse proxy, restrict network, use local accounts carefully; accept residual risk |
| 11 | Scale/density unknown at 40+ VMs | Medium | High | Pilot at target scale; measure; do not assume |
| 12 | Shared storage/SAN integration unqualified | High | High | Local storage only; external backup; no HA |
| 13 | Compliance evidence gaps | Medium | High | Avoid for regulated workloads until certifications/audit evidence exist |
| 14 | Upgrade downtime/data-loss risk | Medium | High | Test upgrades in lab; back up DB and guest data; schedule windows |
| 15 | Skill gap in Linux/KVM | High | Medium | Train staff or engage a consultant; budget 0.25–0.5 FTE |
| 16 | Ecosystem/tooling gaps (Veeam, Terraform, SNMP) | High | Medium | Build custom automation; accept manual processes |

---

## 11. Migration approach if you proceed anyway

Use this only for a **bounded pilot** (P0/P1), not for a full production cutover.

### Phase 0 — Define exit criteria and lab

- Pick 5 representative VMs: one Linux web/API, one Linux DB, one Windows Server, one domain controller/DNS, one appliance.
- Build a single Ubuntu 24.04 amd64 host with `/dev/kvm`, local SSD, and a non-production network segment.
- Install the pinned candidate (`0.4.0-rc.17` at assessment time) and record the exact artifact hashes.
- Define pass/fail: boot, network, storage I/O, reboot, agent restart, console, 7-day soak, backup/restore (external), rollback.

### Phase 1 — Convert and import

- `qemu-img convert -f vmdk -O qcow2` each disk; verify checksums.
- Create the VM definition (CPU/RAM/NIC/disk) and import the qcow2.
- Linux: repair initramfs/GRUB for virtio, NIC naming, fstab, cloud-init/network.
- Windows: offline virtio driver injection, boot repair, activation, network; expect manual work and possible failures.
- Do not convert the domain controller first; start with a stateless Linux service.

### Phase 2 — Network workaround

- Because VLAN tagging is absent, choose one:
  - a single flat network for the pilot,
  - a dedicated physical NIC/bridge per VLAN (limited scale),
  - an external router/firewall for segmentation.
- Document the loss of vDS/NSX equivalence.

### Phase 3 — Data protection workaround

- Install in-guest backup agents (Veeam Agent, restic, etc.) or use external array snapshots.
- Test restore to a separate CHV VM/host.
- Accept that there is no VM-level image restore or CBT.

### Phase 4 — Cutover and rollback

- Power off the source VM; keep the VMDK and VM definition intact.
- Start the CHV VM, validate app health, DNS/IP, AD, and monitoring.
- Rollback = power off CHV VM, power on the source VM. Test this before cutover.
- Cut over one VM at a time; do not batch.

### Phase 5 — Operate and decide

- Run a 30-day pilot with real (but non-critical) workloads.
- Measure: boot time, I/O, network throughput, incident count, operator time, restore time.
- Decide: expand, hold, or revert. Do not expand to critical workloads until the must-have gates are addressed.

---

## 12. What would make CHV viable (roadmap requirements)

These are the changes that would move CHV from "lab/edge" to "SMB production replacement." Each is a requirement, not a wish.

| # | Requirement | Current state | Evidence/owner |
|---|---|---|---|
| V1 | Multi-host dispatch over mTLS with per-node identities | Design-only (ADR-029) | ADR-029; `DEPLOYMENT-ARCHITECTURE.md` §3.3 |
| V2 | HA/failover for VMs and control plane | Absent; ADR-011 rejects control-plane HA | ADR-011 |
| V3 | Live migration (concurrent-write) | Rejected; pause-first only | #394, #656 |
| V4 | Native backup/restore with validation | Hard-fenced `501` | #654 |
| V5 | Snapshots/clones in core-managed mode | At assessment time rejected at accept time; post-rc.23 `main` routes snapshot-create/clone through the Core-journaled stopped-volume E04 path and has local-only Core qualification for delete-snapshot/restore/create/resize (non-local/attached cases remain refused), plus a narrow stopped-VM snapshot-restore artifact qualification (row 4; structural/config validation only, read-only `desired_generation` exposed and Core-managed UI sends it or fails closed when missing/zero/invalid; no KVM/release qualification; no VM memory snapshot/qualified running-VM rollback) | #378/#495 |
| V6 | Shared storage (NFS/SAN) or qualified Ceph/iSCSI | NFS deferred; iSCSI/Ceph unqualified, destroy refuses | ADR-004; backend code |
| V7 | VLAN/802.1Q tagging and trunking | Absent | #517 |
| V8 | Windows qualification + virtio-win + guest tools | Unqualified; no tools | ADR-022; monitor-agent spec |
| V9 | Graphical console (VNC/SPICE) | Serial only | Agent/UI code |
| V10 | VMware import/V2V tooling | Absent; qcow2-only import | `imports.rs` |
| V11 | AD/LDAP/OIDC + MFA | Absent | BFF auth code |
| V12 | Commercial support/SLA | Absent | Repository/governance |
| V13 | Stable GA + completed field window + current support matrix | Not achieved | `docs/release/current-status.md` |
| V14 | Scale/density/throughput evidence at SMB size | No claims; 3–5 VM profile | `DEPLOYMENT-ARCHITECTURE.md` §7 |
| V15 | Rolling upgrades and downgrade/rollback | Absent; forward-only | `DEPLOYMENT-ARCHITECTURE.md` §6 |
| V16 | Backup vendor integration (CBT/VSS) | Absent | Backup fence |
| V17 | Terraform/Ansible/SNMP/syslog ecosystem | Absent | Repository |
| V18 | Encryption at rest / Secure Boot / vTPM | Absent | Security docs |

A realistic SMB decision should treat V1–V13 as **entry criteria**, not roadmap aspirations.

---

## 13. Competitive position (brief)

The SMB is "looking at all the alternatives." On the same must-have gates, the open-source/adjacent options differ sharply:

| Capability | CHV | Proxmox VE | XCP-ng + Xen Orchestra | Hyper-V | Nutanix AHV |
|---|---|---|---|---|---|
| Multi-host cluster | ❌ | ✅ | ✅ | ✅ | ✅ |
| HA/failover | ❌ | ✅ | ✅ | ✅ | ✅ |
| Live migration | ❌ (pause-first only) | ✅ | ✅ | ✅ | ✅ |
| Native backup/restore | ❌ | ✅ (built-in) | ✅ (XO backup) | ✅ | ✅ |
| Snapshots/clones | ❌ (core-managed) | ✅ | ✅ | ✅ | ✅ |
| VLAN/802.1Q | ❌ | ✅ | ✅ | ✅ | ✅ |
| Windows guests | 🟡 unqualified | ✅ | ✅ | ✅ (best) | ✅ |
| Shared storage (NFS/SAN) | ❌ | ✅ | ✅ | ✅ | ✅ (HCI) |
| VMware import | ❌ | 🟡 (qemu-img/manual) | 🟡 (manual) | 🟡 (manual) | 🟡 (tools) |
| Commercial support | ❌ | ✅ | ✅ | ✅ | ✅ |
| License cost | ✅ lowest | ✅ low | ✅ low | 🟡 Windows licensing | ❌ high |
| Maturity | ❌ preview | ✅ mature | ✅ mature | ✅ mature | ✅ mature |

This table is directional and version-sensitive; validate current releases and support terms. Its purpose is to show that CHV's gaps are not inevitable for an open-source/low-cost option — they are specific to CHV's current stage.

---

## 14. Recommendation and decision

### 14.1 Decision

**No-go for the baseline SMB production replacement.** The platform fails 14 of 18 must-have gates, and the failures are architectural (multi-host, HA, migration, backup, networking) rather than tuning issues. Selecting CHV now would make the SMB an early production adopter of a pre-GA platform with no vendor SLA, while rebuilding HA, backup, VLAN, Windows, and migration capabilities outside the product.

**Conditional go for a single-host Linux lab/edge pilot.** If the goal is to gain KVM/CHV experience, reduce license spend on a non-critical environment, or run a Linux-only edge site, CHV is a reasonable low-cost experiment — provided you accept the gaps and keep a rollback path.

### 14.2 Decision rules

Use CHV only if **all** of the following are true:

- The deployment is single-host (or you can wait for multi-host).
- Workloads are Linux and cloud-image-friendly.
- No HA, live migration, or native backup requirement.
- No VLAN/802.1Q requirement, or you can isolate CHV on a flat segment.
- No Windows production workloads.
- You have Linux/KVM skills or a consultant.
- You can tolerate a pre-GA release and community-only support.

Do **not** use CHV if any of the following are true:

- You need a 2+ host cluster or HA.
- You need live migration or maintenance-mode evacuation.
- You need image-level backup/restore or Veeam integration.
- You need VLANs/trunking or existing network segmentation.
- You run Windows Server production workloads.
- You need AD/SSO/MFA or compliance certifications.
- You need a vendor SLA or reference customers.

### 14.3 Re-evaluation triggers

Re-run this assessment when CHV announces:

1. A stable `v0.4.0` (or later) with a completed 21–30 day field window and a current support matrix.
2. ADR-029 multi-host implemented and `MULTI-HOST-VERIFIED`.
3. Backup/restore implemented and restore-tested.
4. Snapshot/clone available in the shipped core-managed mode.
5. VLAN support (#517) and IPv6 tenant networking.
6. Windows qualification with virtio-win, guest tools, graphical console, Secure Boot/vTPM.
7. A commercial support/SLA offering and at least one reference SMB deployment.
8. Scale evidence at 40–100 VMs and 3+ hosts.

Until then, treat CHV as a promising project to pilot, not a VMware replacement to bet the business on.

---

## 15. Procurement questions and data to collect

Ask the CHV maintainers/vendor (or verify in a pilot):

1. What is the exact stable release and support matrix I can deploy today, with evidence?
2. Is multi-host implemented? If not, when, and what is the qualification plan?
3. Is there a commercial support/SLA offering? What are the response/restore targets?
4. How do I back up and restore a 40-VM estate? What is the tested RPO/RTO?
5. How do I import 40 VMs from VMware, including Windows and domain controllers? What tooling exists?
6. How do I connect VMs to my existing VLANs without redesigning the network?
7. What is the tested scale (VMs/host, hosts/cluster, IOPS/throughput)?
8. What is the Windows support statement, including virtio drivers, guest tools, Secure Boot, and vTPM?
9. What is the HA/failover design, and what is the tested failover time?
10. What is the upgrade/rollback procedure, and what downtime does it require?
11. What security certifications/pen-test evidence exist?
12. What is the roadmap for snapshots, shared storage, AD/SSO, and backup vendor integration?
13. Who else runs this in production at my size, and can I speak to them?
14. What happens if the project is abandoned? What is the exit path?

Collect from your own estate:

- VM inventory by OS, criticality, CPU/RAM/disk, and dependency.
- Network diagram with VLANs, subnets, trunk ports, and firewall rules.
- Storage inventory: capacity, IOPS, protocols (NFS/iSCSI/FC), and snapshots.
- Backup/RPO/RTO requirements and current restore test results.
- AD/SSO/MFA and compliance requirements.
- Windows licensing/activation constraints.
- Skills inventory and training budget.
- Current VMware quote/renewal and 3-year TCO.

---

## 16. Appendix A — Evidence index

| Claim | Evidence |
|---|---|
| Technical Preview; stable v0.3.0; rc candidate unqualified | `README.md`; `docs/release/current-status.md` |
| Single host only | `docs/DEPLOYMENT-ARCHITECTURE.md` §3.3, §7 |
| No multi-host dispatch | `crates/chv-controlplane-service/src/node_client.rs:257`; `crates/chv-agent-core/src/agent_server.rs:357`; ADR-029 |
| No HA; control-plane single writer | ADR-011; `docs/DEPLOYMENT-ARCHITECTURE.md` §5 UC-9 |
| Pause-first migration only; live rejected | `docs/specs/component/live-migration-spec.md`; #394/#656 |
| Backup hard-fenced `501` | `crates/chv-webui-bff/src/handlers/backups.rs:25`; `crates/chv-controlplane-service/src/backup_worker.rs:492` |
| Snapshot/clone rejected on core-managed | `crates/chv-controlplane-service/src/lifecycle.rs:388-441`; `docs/specs/ops/mode-feature-matrix.md` |
| No VLAN | `docs/specs/ops/chvctl-cli-spec.md`; `crates/chv-controlplane-store/src/networks.rs:27`; #517 |
| IPv4-only tenant firewall | `crates/chv-nwd-core/src/firewall.rs:921` |
| Local file/LVM qualified; iSCSI/Ceph unqualified | `docs/DEPLOYMENT-ARCHITECTURE.md` §7; `crates/chv-stord-backends/src/iscsi.rs:723`, `ceph.rs:491` |
| NFS deferred | `docs/specs/adr/004-storage-datapath.md` |
| qcow2-only VM import | `crates/chv-webui-bff/src/handlers/imports.rs:79` |
| Windows unqualified; no virtio-win/guest tools | ADR-022; `docs/specs/contracts/chv-vm-boot-contract-v1.md` §24; `docs/specs/component/chv-monitor-agent-spec.md:17` |
| Serial console only | `docs/ARCHITECTURE.md`; agent/UI code (no VNC/SPICE) |
| No AD/LDAP/OIDC/MFA | BFF auth code and docs |
| RBAC/quotas/audit/metrics | `docs/specs/ops/mode-feature-matrix.md`; `docs/OBSERVABILITY.md`; BFF handlers |
| Upgrade/rollback gaps | `docs/DEPLOYMENT-ARCHITECTURE.md` §6 |
| Scale not claimed | `docs/DEPLOYMENT-ARCHITECTURE.md` §7 |
| Release defect history | `docs/release/current-status.md`; `docs/GAP_ANALYSIS.md`; `CHANGELOG.md` |

## 17. Appendix B — Glossary

| Term | Meaning |
|---|---|
| CHV | The control plane/platform assessed here (not the VMM) |
| Cloud Hypervisor | The VMM binary (`cloud-hypervisor`) pinned to v53.0 |
| Core-managed | The shipped lifecycle authority mode; single-writer Core authority |
| Core-native | Opt-in mode without the legacy compatibility stack |
| BFF | Backend-for-frontend HTTP API embedded in `chv-controlplane` |
| stord | `chv-stord`, the current storage daemon |
| nwd | `chv-nwd`, the network daemon |
| KVM-VERIFIED | Real-KVM evidence on a single host |
| Stage C | The 21–30 day field-qualification window |
| Pause-first | Stop-the-world migration; VM paused for full transfer |
| ADR | Architecture Decision Record |

## 18. Appendix C — Scoring detail

Internal mapping: **Met = 4, Partial = 1.5, Unverified = 0.5, Gap = 0, N/A excluded.** Partial is deliberately scored at 1.5 rather than 2.0 because "coded but unqualified," "manual," or "legacy-only" is not half a production capability. Category scores are the mean of their requirements.

| Category | Weight (Scenario A) | Score (0–4) | Weighted points |
|---|---|---|---|
| R1 Business/commercial | 15% | 2.00 | 0.300 |
| R2 Platform/scale | 10% | 0.50 | 0.050 |
| R3 Compute/guest | 12% | 1.09 | 0.131 |
| R4 Storage | 12% | 0.82 | 0.098 |
| R5 Networking | 12% | 1.86 | 0.223 |
| R6 Availability/DR | 15% | 0.27 | 0.041 |
| R7 Operations | 10% | 2.36 | 0.236 |
| R8 Security | 8% | 1.54 | 0.123 |
| R9 Migration/interop | 8% | 0.45 | 0.036 |
| R10 Support/maturity | 8% | 0.30 | 0.024 |
| **Total** | **100%** | — | **≈ 1.26 / 4 → 31.5% ≈ 32/100** |

The exact number is less important than the gate result. Scenario B (single-host Linux lab/edge) uses a different weight set — cost, lifecycle, local storage, and API/UI dominate, while HA/backup/multi-host are out of scope — and is therefore reported as a **conditional fit** rather than a directly comparable percentage. The category scores intentionally do not reward Windows, VLAN, or shared-storage capabilities that a lab does not need; a lab-specific score would be higher, but it would not change the gate result for production.

---

*End of assessment.*
