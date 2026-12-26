<p class="coordination-note">
	Host actions are explicit operator actions and can be blocked; no automatic evacuation or HA
	failover is performed. Drain host is the explicit operator trigger for a bounded control-plane
	re-home plan where the node authority supports it; maintenance windows, scheduling pause,
	health failure, or an unreachable host never start a plan. Drain host defaults to no stop
	opt-in: preflight-clean migratable instances follow the re-home path, while
	non-evacuable/refused instances stay running and block drain. With the explicit stop opt-in,
	migratable instances still follow the re-home path and only non-evacuable/refused instances
	are explicitly stopped; the opt-in is never silently converted into migration. Enter maintenance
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
