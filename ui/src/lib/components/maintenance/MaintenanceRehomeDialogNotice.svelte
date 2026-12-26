<script lang="ts">
	import {
		maintenanceEntryBlockReasons,
		type MaintenanceRehomeLoadState,
		type MaintenanceRehomeSummaryView
	} from '#lib/webui/maintenance.ts';

	interface Props {
		state: MaintenanceRehomeLoadState;
		summary: MaintenanceRehomeSummaryView | null;
	}

	let { state, summary }: Props = $props();
</script>

{#if state === 'loading'}
	<p class="dialog-rehome-status" role="status">Checking persisted re-home status…</p>
{:else if state === 'error'}
	<p class="dialog-rehome-status" role="status">
		Persisted re-home status could not be loaded; Enter maintenance may still be refused by the
		control plane.
	</p>
{:else if state === 'ready' && summary?.blocksMaintenanceEntry}
	<p class="dialog-rehome-warning" role="status">
		Persisted re-home/drain status blocks Enter maintenance: {maintenanceEntryBlockReasons(
			summary
		).join(', ')}. This action does not cancel or resolve it.
	</p>
{/if}

<style>
	.dialog-rehome-warning,
	.dialog-rehome-status {
		margin: 0;
		padding: 0.45rem 0.6rem;
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		color: var(--shell-text-secondary);
		font-size: var(--chv-text-xs);
		line-height: 1.45;
	}

	.dialog-rehome-warning {
		border-color: var(--chv-color-warning, #b45309);
		color: var(--chv-color-warning, #b45309);
	}
</style>
