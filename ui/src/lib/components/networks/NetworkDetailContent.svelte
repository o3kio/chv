<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import NetworkSummaryPanel from './NetworkSummaryPanel.svelte';
	import NetworkConfigurationPanel from './NetworkConfigurationPanel.svelte';
	import NetworkAttachedInstancesTable from './NetworkAttachedInstancesTable.svelte';
	import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';
	import { notAvailable, valueOrNotObserved } from '#lib/webui/detail-presentation.ts';
	import { Activity, Box } from 'lucide-svelte';

	interface Props {
		detail: NetworkDetailModel;
	}

	let { detail }: Props = $props();
</script>

{#if detail.currentTab === 'configuration'}
	<NetworkConfigurationPanel {detail} />
{:else if detail.currentTab === 'monitoring'}
	<SectionCard title="Network monitoring" icon={Activity}>
		<div class="unavailable-note">
			<strong>Not available</strong>
			<p>
				The monitoring subsystem exposes host and instance targets only. Network-level time
				series are not available from this control plane; no utilization values are inferred.
			</p>
		</div>
	</SectionCard>
{:else if detail.currentTab === 'instances'}
	<SectionCard title="Attached instances" icon={Box} badgeLabel={String(detail.attached_vms.length)}>
		<NetworkAttachedInstancesTable {detail} />
	</SectionCard>
{:else if detail.currentTab === 'tasks'}
	<SectionCard title="Network tasks" icon={Activity}>
		<PropertyGrid
			columns={2}
			properties={[
				{
					label: 'Last operation',
					...valueOrNotObserved(
						detail.last_task,
						'The network detail endpoint did not supply a last task label.'
					)
				},
				{
					label: 'Task history',
					...notAvailable(
						'Network detail supplies only the last task label; task status, actor, timestamps and failure records are not available. Open the Tasks workspace for fleet task history.'
					)
				}
			]}
		/>
		<p class="workspace-link"><a href="/tasks">Open Tasks workspace</a></p>
	</SectionCard>
{:else if detail.currentTab === 'events'}
	<SectionCard title="Network events" icon={Activity}>
		<div class="unavailable-note">
			<strong>Not available</strong>
			<p>
				The network detail endpoint does not supply event history. Cluster audit events remain
				available in the Events workspace.
			</p>
			<a href="/events">Open Events</a>
		</div>
	</SectionCard>
{:else}
	<NetworkSummaryPanel {detail} />
{/if}

<style>
	.unavailable-note {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-secondary);
	}

	.unavailable-note p {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}

	.unavailable-note a,
	.workspace-link a {
		color: var(--shell-accent);
		font-size: var(--chv-text-xs);
		font-weight: 600;
	}

	.workspace-link {
		margin: 0.75rem 0 0;
	}
</style>
