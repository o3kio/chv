<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { Activity, AlertCircle } from 'lucide-svelte';
	import type { VmListItem } from '#lib/bff/types.ts';

	interface Props {
		items: VmListItem[];
		totalItems: number;
		observedRunning: number;
		desiredRunning: number;
		observedUnknown: number;
		attentionVms: VmListItem[];
	}

	let {
		items,
		totalItems,
		observedRunning,
		desiredRunning,
		observedUnknown,
		attentionVms
	}: Props = $props();
</script>

<SectionCard title="Instance summary" icon={Activity} badgeLabel={items.length > 0 ? 'Page' : 'Idle'}>
	<div class="dispatch-cue">
		<span>
			{#if items.length > 0}
				{observedRunning} observed running and {desiredRunning} desired running among {items.length} instance{items.length === 1 ? '' : 's'} on this page{#if totalItems > items.length} ({totalItems} matching in total){/if}{#if observedUnknown > 0} ({observedUnknown} without an observation on this page){/if}.
			{:else}
				No instances have been reported for this page.
			{/if}
		</span>
	</div>
</SectionCard>

<SectionCard title="Needs attention" icon={AlertCircle} badgeLabel={String(attentionVms.length)}>
	{#if attentionVms.length === 0}
		<p class="empty-hint">No instance on this page reports degradation or active alerts.</p>
	{:else}
		<ul class="attention-list">
			{#each attentionVms as vm}
				<li>
					<a href={`/vms/${vm.vm_id}`} class="attention-card">
						<div class="attention-card__main">
							<span class="res-name">{vm.name}</span>
							<span class="res-issue">{vm.alerts || 0} alerts / {vm.health}</span>
						</div>
					</a>
				</li>
			{/each}
		</ul>
	{/if}
</SectionCard>

<style>
	.dispatch-cue {
		display: flex;
		flex-direction: column;
		gap: 0.45rem;
		padding: 0.1rem 0;
	}

	.dispatch-cue span {
		font-size: var(--chv-text-xs);
		line-height: 1.5;
		color: var(--shell-text-muted);
	}

	.attention-list {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		list-style: none;
		padding: 0;
		margin: 0;
	}

	.attention-card {
		display: flex;
		align-items: center;
		min-height: 44px;
		padding: 0.5rem 0.75rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
		color: var(--chv-color-neutral-800);
		border-left: 2px solid var(--color-danger);
	}

	.attention-card__main {
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
	}

	.res-name {
		font-size: 11px;
		font-weight: 800;
		color: var(--chv-color-neutral-900);
	}

	.res-issue {
		font-size: 9px;
		color: var(--color-danger);
		font-weight: 700;
		text-transform: uppercase;
	}
</style>
