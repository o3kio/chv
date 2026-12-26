<p class="coordination-note">
	Host actions are explicit operator actions and can be blocked; no automatic evacuation or HA
	failover is performed. Drain host is the explicit operator trigger for a bounded control-plane
	re-home plan where the node authority supports it; maintenance windows, scheduling pause,
	health failure, or an unreachable host never start a plan. Drain host defaults to no stop
	opt-in: on core-managed hosts, preflight-clean migratable instances follow the re-home path,
	while preflight-refused or Blocked instances stay running and block drain. With the explicit
	stop opt-in, core-managed hosts still re-home preflight-clean migratable instances and only
	explicitly stop preflight-refused or Blocked instances (failed/rolled-back/cancelled outcomes
	are neither migrated nor stopped); legacy hosts stop affected instances. Enter maintenance
	forces only with a reason and never stops or migrates instances; it is refused while persisted
	re-home/drain status blocks entry. Exit maintenance requires fresh host evidence. Re-home plan
	status is read-only here; plan cancel, resume, or retry controls are not exposed.
</p>

<style>
	.coordination-note {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		background: var(--shell-surface-muted);
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		line-height: 1.45;
	}
</style>
