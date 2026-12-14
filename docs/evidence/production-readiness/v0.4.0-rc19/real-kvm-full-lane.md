# Exact-tag real-KVM full lane — v0.4.0-rc.19

**Status: NOT RUN. No result is claimed.**

- The lane is the `chv-kvm` 6/6 qualification (`m4.3`–`m4.8`) that must run on
  the exact `v0.4.0-rc.19` ref before promotion.
- No self-hosted runner is registered for the repository
  (`actions/runners` total is `0`), so the workflow could not be dispatched.
- A local attempt on the shared test host was **abandoned as non-evidence**.
  The lane's host-wide assertion ("one `cloud-hypervisor` process") counts the
  three lab nodes, an unrelated `mcc-ci` VM, and qualification VMs sharing the
  same kernel. A control-plane restart during the attempt also raced the
  agent's one-shot enrollment (#1035). Attempt logs are preserved locally but
  are not qualification evidence.
- The stage-C clean install and day-1 drill are recorded separately
  ([clean-install-day1.md](clean-install-day1.md)); they are not a substitute
  for this lane.

Re-run this lane on a dedicated self-hosted runner at
`8d7b3a94f4790c0a48318d865cd76097b45871ca` and replace this page with the run
result.
