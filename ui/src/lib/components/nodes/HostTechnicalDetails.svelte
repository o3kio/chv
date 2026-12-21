<script lang="ts">
	import ExpertDisclosure from '#lib/components/shell/ExpertDisclosure.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import { nodeObservationFromPlacement } from '#lib/webui/node-state.ts';
	import {
		formatBytes,
		notAvailable,
		recordedFailures,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';
	import { getTaskStatusMeta } from '#lib/webui/tasks.ts';

	interface Props {
		summary: NodeDetailModel['summary'];
		tasks: NodeDetailModel['recent_tasks'];
		nowMs: number;
		receivedAtMs: number | null;
	}

	let { summary, tasks, nowMs, receivedAtMs }: Props = $props();

	const observation = $derived(
		nodeObservationFromPlacement(summary.placement, nowMs, receivedAtMs)
	);
	const failedTasks = $derived(
		recordedFailures(tasks).map((task) => ({
			...task,
			error_code: sanitizeDiagnosticText(task.error_code),
			error_message: sanitizeDiagnosticText(task.error_message)
		}))
	);

	const technicalProps = $derived.by(() => {
		const items: Array<{
			label: string;
			value: string;
			subtext?: string;
			href?: string;
			copyLabel?: string;
		}> = [
			{
				label: 'Stable host ID',
				...valueOrNotAvailable(summary.node_id, 'Host ID was not supplied.'),
				...(summary.node_id ? { copyLabel: 'Host ID' } : {})
			},
			{
				label: 'Cluster',
				...valueOrNotAvailable(summary.cluster, 'Cluster membership was not supplied.')
			},
			{
				label: 'Version',
				...valueOrNotAvailable(summary.version, 'Host agent version was not supplied.')
			}
		];
		items.push(
			summary.hypervisor_capabilities && summary.hypervisor_capabilities.length > 0
				? {
						label: 'Hypervisor capabilities',
						value: summary.hypervisor_capabilities.join(', ')
					}
				: {
						label: 'Hypervisor capabilities',
						...notAvailable('The host detail endpoint did not return hypervisor capabilities.')
					}
		);
		items.push({
			label: 'Uptime',
			value: summary.uptime || 'Not observed',
			subtext: summary.uptime ? undefined : 'No uptime report was supplied by the host agent.'
		});
		items.push({
			label: 'Last check-in',
			value: summary.last_checkin || 'Not observed',
			subtext: summary.last_checkin ? undefined : 'No check-in timestamp was supplied by the host agent.'
		});
		items.push({
			label: 'Observation source',
			value: observation.source ?? 'Not available',
			subtext:
				observation.source ??
				'The host detail endpoint did not return an observation source; observation age is supplied by placement metadata.'
		});

		const placement = summary.placement;
		if (!placement) {
			items.push({
				label: 'Placement projection',
				...notAvailable('Host detail did not return placement policy or allocation metadata.')
			});
			return items;
		}
		items.push(
			{ label: 'Placement schedulable', value: placement.schedulable ? 'Yes' : 'No' },
			{ label: 'Placement health', value: placement.derived_health || 'Not observed' },
			{ label: 'CPU capacity (threads)', value: String(placement.cpu_threads) },
			{ label: 'CPU allocated (threads)', value: String(placement.cpu_committed) },
			{ label: 'CPU free (threads)', value: String(placement.cpu_free) },
			{ label: 'Memory capacity', value: formatBytes(placement.memory_bytes) },
			{ label: 'Memory allocated', value: formatBytes(placement.memory_committed) },
			{ label: 'Memory free', value: formatBytes(placement.memory_free) },
			{
				label: 'Storage classes',
				value: placement.storage_classes.length > 0 ? placement.storage_classes.join(', ') : 'None advertised'
			},
			{
				label: 'Network capabilities',
				value:
					placement.network_capabilities.length > 0
						? placement.network_capabilities.join(', ')
						: 'None advertised'
			},
			{
				label: 'Placement labels',
				value:
					Object.keys(placement.labels).length > 0
						? Object.entries(placement.labels)
								.map(([key, value]) => `${key}=${value}`)
								.join(', ')
						: 'None supplied'
			}
		);
		return items;
	});

</script>

<ExpertDisclosure
	title="Technical details"
	description="Stable identifiers, placement policy, allocation and capabilities supplied for this host. Recorded failures appear only when the control plane supplies them."
>
	<PropertyGrid properties={technicalProps} columns={2} />
	<p class="note">
		Observation source: {observation.source ?? 'Not available'}. Allocation values come from the placement projection; utilization is shown under Monitoring.
	</p>
	{#if failedTasks.length > 0}
		<div class="failures" data-testid="recorded-failures">
			<h4>Recorded failures</h4>
			{#each failedTasks as task (task.task_id)}
				{@const statusMeta = getTaskStatusMeta(task.status)}
				<div class="failure-row">
					<span>{task.summary || task.operation}</span>
					<StatusBadge
						label={statusMeta.label}
						tone={statusMeta.tone}
						domain="task"
						value={task.status}
						domainLabelOverride={statusMeta.label}
					/>
					{#if task.error_code}<code>{task.error_code}</code>{/if}
					{#if task.error_message}<span>{task.error_message}</span>{/if}
				</div>
			{/each}
		</div>
	{/if}
</ExpertDisclosure>

<style>
	.note {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}

	.failures {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}

	.failures h4 {
		margin: 0;
		font-size: var(--chv-text-xs);
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--shell-text-muted);
	}

	.failure-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.45rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		overflow-wrap: anywhere;
	}
</style>
