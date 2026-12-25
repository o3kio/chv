<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import VmTechnicalDetails from './VmTechnicalDetails.svelte';
	import VmSummaryAttachments from './VmSummaryAttachments.svelte';
	import { Activity } from 'lucide-svelte';
	import type { AttachedNic, AttachedVolume, RelatedTask } from '#lib/bff/types.ts';
	import {
		activeOperationFromTasks,
		healthPresentation,
		taskStatusTone,
		valueOrNotAvailable,
		valueOrNotObserved
	} from '#lib/webui/detail-presentation.ts';
	import { formatVmLabels } from '#lib/webui/vm-metadata.ts';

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
		platformUuid?: string | null;
		description?: string | null;
		labels?: Record<string, string>;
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
		snapshotCount = 0,
		platformUuid = null,
		description = null,
		labels = {}
	}: Props = $props();

	const healthSignal = $derived(healthPresentation(health));
	const activeOperation = $derived(activeOperationFromTasks(recentTasks));
	const host = $derived(
		valueOrNotAvailable(nodeId, 'Host placement was not supplied for this instance.')
	);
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

	const labelText = $derived(formatVmLabels(labels));
	const descriptionText = $derived(description?.trim() ?? '');
	const summaryProps = $derived([
		{
			label: 'Description',
			value: descriptionText || 'Not provided',
			...(descriptionText
				? {}
				: { subtext: 'No description was supplied by the control plane.' })
		},
		{
			label: 'Labels',
			value: labelText || 'None',
			...(labelText ? {} : { subtext: 'No labels are assigned to this instance.' })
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
			label: 'Active operation',
			value: activeOperation.value,
			subtext: activeOperation.subtext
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

<VmTechnicalDetails
	{vmId}
	{nodeId}
	{name}
	{powerState}
	{powerStateSource}
	{volumes}
	{nics}
	{recentTasks}
	{snapshotCount}
	{platformUuid}
/>

<VmSummaryAttachments {volumes} {nics} />

<SectionCard title="Recent tasks" icon={Activity}>
	<TaskTimeline tasks={timelineTasks} />
</SectionCard>
