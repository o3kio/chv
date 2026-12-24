<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { Clock } from 'lucide-svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import type { MaintenanceWindowView } from '#lib/webui/maintenance.ts';

	interface Props {
		windows: MaintenanceWindowView[];
		canOperate: boolean;
		roleHint?: string | null;
		onCancel: (window: MaintenanceWindowView) => void;
	}

	let { windows, canOperate, roleHint = null, onCancel }: Props = $props();

	function statusTone(status: string): ShellTone {
		const s = status.toLowerCase();
		if (s === 'completed') return 'healthy';
		if (s === 'active' || s === 'scheduled') return 'warning';
		return 'unknown';
	}
</script>

<SectionCard title="Maintenance windows" icon={Clock} badgeLabel={String(windows.length)}>
	<p class="window-copy">
		Windows are coordination records: creating, activating, ending, or cancelling a window does
		not enter maintenance, pause scheduling, drain, stop, or move instances.
	</p>
	{#if windows.length === 0}
		<p class="empty-hint">No maintenance windows recorded.</p>
	{:else}
		<div class="window-registry">
			{#each windows as window (window.window_id)}
				<div class="window-entry">
					<div class="window-main">
						<span class="window-title">{window.reason || window.window_id}</span>
						<div class="window-meta">
							<span>Scope: {window.scopeKind || 'unknown'} · {window.scopeLabel}</span>
							<span>Starts: {window.startsAt}</span>
							<span>Ends: {window.endsAt}</span>
							<span>Affected hosts: {window.affectedNodesLabel}</span>
							{#if window.requestedBy}<span>Requested by: {window.requestedBy}</span>{/if}
							{#if window.updatedBy}<span>Updated by: {window.updatedBy}</span>{/if}
							{#if window.startedAt !== '—'}<span>Started: {window.startedAt}</span>{/if}
							{#if window.endedAt !== '—'}<span>Ended: {window.endedAt}</span>{/if}
						</div>
					</div>
					<div class="window-actions">
						<StatusBadge label={window.status} tone={statusTone(window.status)} />
						{#if window.cancellable}
							<Button
								variant="secondary"
								size="sm"
								disabled={!canOperate}
								ariaLabel={`Cancel maintenance window ${window.reason || window.window_id}`}
								onclick={() => onCancel(window)}
							>
								Cancel window
							</Button>
						{/if}
					</div>
				</div>
			{/each}
		</div>
	{/if}
	{#if roleHint}
		<p class="role-hint" role="status">{roleHint}</p>
	{/if}
</SectionCard>

<style>
	.window-copy {
		margin: 0 0 0.5rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		line-height: 1.45;
	}
	.window-registry {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}
	.window-entry {
		display: flex;
		justify-content: space-between;
		align-items: flex-start;
		gap: 1rem;
		padding: 0.5rem 0.75rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
	}
	.window-main {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-width: 0;
	}
	.window-title {
		font-size: 11px;
		font-weight: 700;
		color: var(--chv-color-neutral-900);
	}
	.window-meta {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		font-size: 10px;
		color: var(--chv-color-neutral-500);
	}
	.window-actions {
		display: flex;
		flex-direction: column;
		align-items: flex-end;
		gap: 0.35rem;
		flex-shrink: 0;
	}
	.role-hint {
		margin: 0.5rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.empty-hint {
		font-size: 11px;
		color: var(--chv-color-neutral-400);
		padding: 1rem;
		text-align: center;
	}
</style>
