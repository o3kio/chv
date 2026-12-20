<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import VMMetricsWidget from './VMMetricsWidget.svelte';
	import VmTechnicalDetails from './VmTechnicalDetails.svelte';
	import VmSummaryAttachments from './VmSummaryAttachments.svelte';
	import { Activity } from 'lucide-svelte';
	import type { AttachedNic, AttachedVolume, RelatedTask } from '#lib/bff/types.ts';
	import {
		activeOperationFromTasks,
		healthPresentation,
		notObserved,
		sourceExplanation,
		taskStatusTone,
		valueOrNotAvailable,
		valueOrNotObserved
	} from '#lib/webui/detail-presentation.ts';

	interface Props {
		vmId?: string;
		name?: string;
		nodeId?: string;
		desiredPowerState?: string;
		powerState: string;
		/** #799: real observation only; null/undefined when unobserved. */
		observedPowerState?: string | null;
		powerStateSource?: string;
		health: string;
		cpu: string;
		memory: string;
		volumes?: AttachedVolume[];
		nics?: AttachedNic[];
		recentTasks?: RelatedTask[];
		snapshotCount?: number;
	}

	let {
		vmId = '',
		name = '',
		nodeId = '',
		desiredPowerState = '',
		powerState,
		observedPowerState = null,
		powerStateSource = '',
		health,
		cpu,
		memory,
		volumes = [],
		nics = [],
		recentTasks = [],
		snapshotCount = 0
	}: Props = $props();

	// #799: the posture donut counts real observations only.
	const observed = $derived((observedPowerState ?? 'unknown').toLowerCase());
	const healthSignal = $derived(healthPresentation(health));
	const activeOperation = $derived(activeOperationFromTasks(recentTasks));
	const host = $derived(
		valueOrNotAvailable(nodeId, 'Host placement was not supplied for this instance.')
	);
	const instanceId = $derived(valueOrNotAvailable(vmId, 'Instance ID was not supplied.'));
	const desired = $derived(
		valueOrNotAvailable(
			desiredPowerState,
			'No desired power state was supplied by the control plane.'
		)
	);
	const observedState = $derived(
		valueOrNotObserved(
			observedPowerState,
			'No agent observation of runtime power state was recorded.'
		)
	);
	const cpuValue = $derived(
		valueOrNotAvailable(cpu, 'Configured vCPU allocation was not supplied.')
	);
	const memoryValue = $derived(
		valueOrNotAvailable(memory, 'Configured memory allocation was not supplied.')
	);

	const summaryProps = $derived([
		{
			label: 'Instance',
			value: name || 'Not available',
			subtext: name ? undefined : 'Instance name was not supplied.'
		},
		{
			label: 'Reported power state',
			value: powerState || 'Not observed',
			subtext: powerStateSource
				? sourceExplanation(powerStateSource)
				: 'No state source was reported.'
		},
		{
			label: 'Desired power state',
			value: desired.value,
			subtext: desired.subtext ?? 'Control-plane desired state; not an observation.'
		},
		{
			label: 'Observed power state',
			value: observedState.value,
			subtext: observedState.subtext ?? 'Agent-reported runtime observation.'
		},
		{
			label: 'Health',
			value: healthSignal.value,
			tone: healthSignal.rowTone,
			subtext: healthSignal.subtext ?? 'Reported health signal; never inferred from power state.'
		},
		{
			label: 'Freshness',
			...notObserved(
				'Instance detail does not include an observation timestamp; freshness cannot be computed from fetch time.'
			)
		},
		{
			label: 'Active operation',
			value: activeOperation.value,
			subtext: activeOperation.subtext
		},
		{
			label: 'State source',
			value: powerStateSource || 'Not available',
			subtext: sourceExplanation(powerStateSource)
		},
		{
			label: 'vCPUs (allocated)',
			value: cpuValue.value,
			subtext: cpuValue.subtext ?? 'Configured allocation; utilization is under Monitoring.'
		},
		{
			label: 'Memory (allocated)',
			value: memoryValue.value,
			subtext: memoryValue.subtext ?? 'Configured allocation; utilization is under Monitoring.'
		},
		{
			label: 'Instance ID',
			...instanceId,
			...(vmId ? { copyLabel: 'Instance ID' } : {})
		},
		{
			label: 'Host',
			value: host.value,
			...(nodeId
				? { href: `/nodes/${nodeId}`, copyLabel: 'Host ID', copyValue: nodeId }
				: { subtext: host.subtext })
		}
	]);

	const timelineTasks = $derived(
		recentTasks.map((task) => ({ ...task, tone: taskStatusTone(task.status) }))
	);
</script>

<SectionCard title="Instance summary" icon={Activity}>
	<PropertyGrid properties={summaryProps} columns={3} />
</SectionCard>

<VMMetricsWidget vms={{
	total: 1,
	// #799: the posture donut counts real observations only.
	running: observed === 'running' ? 1 : 0,
	stopped: observed === 'stopped' ? 1 : 0,
	error:
		observed === 'failed' || observed === 'error' || health.toLowerCase() === 'error' ? 1 : 0
}} />

<VmTechnicalDetails
	{vmId}
	{nodeId}
	{powerStateSource}
	{volumes}
	{nics}
	{recentTasks}
	{snapshotCount}
/>

<VmSummaryAttachments {volumes} {nics} />

<SectionCard title="Recent tasks" icon={Activity}>
	<TaskTimeline tasks={timelineTasks} />
</SectionCard>
