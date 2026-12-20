<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import HostSummaryTab from './HostSummaryTab.svelte';
	import HostInstancesTable from './HostInstancesTable.svelte';
	import HostTechnicalDetails from './HostTechnicalDetails.svelte';
	import TargetMonitoringPanel from '#lib/components/monitoring/TargetMonitoringPanel.svelte';
	import { Activity, Box, Info } from 'lucide-svelte';
	import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';
	import { nodeDetailTone } from '#lib/webui/node-detail-view.ts';
	import { valueOrNotAvailable } from '#lib/webui/detail-presentation.ts';

	interface Props {
		detail: NodeDetailModel;
		nowMs: number;
		receivedAtMs: number | null;
	}

	let { detail, nowMs, receivedAtMs }: Props = $props();

	const timelineTasks = $derived(
		detail.recent_tasks.map((task) => ({ ...task, tone: nodeDetailTone(task.status) }))
	);

	const configProps = $derived(
		detail.configuration.map((item) => {
			const honest = item.value?.trim()
				? { value: item.value }
				: valueOrNotAvailable(item.value, 'Not supplied by the host detail endpoint.');
			if (item.label === 'Host ID') {
				return {
					label: 'Host identifier',
					...honest,
					...(item.value?.trim() ? { copyLabel: 'Host ID' } : {})
				};
			}
			return { label: item.label, ...honest };
		})
	);
</script>

{#if detail.currentTab === 'configuration'}
	<SectionCard title="Host configuration" icon={Info}>
		<PropertyGrid properties={configProps} columns={2} />
	</SectionCard>
	<HostTechnicalDetails
		summary={detail.summary}
		tasks={detail.recent_tasks}
		{nowMs}
		{receivedAtMs}
	/>
{:else if detail.currentTab === 'monitoring'}
	<SectionCard title="Host metrics" icon={Activity}>
		<TargetMonitoringPanel
			targetKind="node"
			targetId={detail.summary.node_id}
			metricIds={[
				'node.cpu.capacity_ratio',
				'node.cpu.load1',
				'node.memory.available_bytes',
				'node.swap.used_bytes',
				'node.fs.available_bytes',
				'node.net.rx_bytes_total',
				'node.net.tx_bytes_total',
				'node.block.read_bytes_total',
				'node.block.write_bytes_total'
			]}
		/>
	</SectionCard>
{:else if detail.currentTab === 'vms'}
	<SectionCard title="Instances on this host" icon={Box} badgeLabel={String(detail.hosted_vms.length)}>
		<p class="relationship-note">
			Volumes and networks are attached to instances. Open an instance to inspect its attachments.
		</p>
		<HostInstancesTable vms={detail.hosted_vms} />
	</SectionCard>
{:else if detail.currentTab === 'tasks'}
	<SectionCard title="Host tasks" icon={Activity}>
		<TaskTimeline tasks={timelineTasks} />
	</SectionCard>
{:else if detail.currentTab === 'events'}
	<SectionCard title="Host events" icon={Activity}>
		<div class="unavailable-note">
			<strong>Not available</strong>
			<p>
				This host detail endpoint does not supply event history. Cluster audit events remain
				available in the Events workspace.
			</p>
			<a href="/events">Open Events</a>
		</div>
	</SectionCard>
{:else}
	<HostSummaryTab {detail} {nowMs} {receivedAtMs} />
{/if}

<style>
	.relationship-note {
		margin: 0 0 0.65rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}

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

	.unavailable-note a {
		color: var(--shell-accent);
		font-size: var(--chv-text-xs);
		font-weight: 600;
	}
</style>
