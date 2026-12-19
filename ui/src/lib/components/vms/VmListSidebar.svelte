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
		<p>Observed and desired power states are reported separately.</p>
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

	.dispatch-cue p {
		margin: 0;
		font-size: var(--chv-text-sm);
		line-height: 1.45;
		color: var(--shell-text);
	}

	.dispatch-cue span {
		font-size: var(--chv-text-xs);
		line-height: 1.5;
		color: var(--shell-text-muted);
	}
</style>
