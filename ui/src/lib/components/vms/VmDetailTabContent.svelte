<script lang="ts">
	import VmSnapshots from '#lib/components/vms/VmSnapshots.svelte';
	import VmConsoleTab from '#lib/components/vms/VmConsoleTab.svelte';
	import VmMetricsTab from '#lib/components/vms/VmMetricsTab.svelte';
	import TargetMonitoringPanel from '#lib/components/monitoring/TargetMonitoringPanel.svelte';
	import GuestAgentCard from '#lib/components/monitoring/GuestAgentCard.svelte';
	import GuestFilesystemsCard from '#lib/components/monitoring/GuestFilesystemsCard.svelte';
	import GuestChecksCard from '#lib/components/monitoring/GuestChecksCard.svelte';
	import GuestProcessesCard from '#lib/components/monitoring/GuestProcessesCard.svelte';
	import VmTasksTab from '#lib/components/vms/VmTasksTab.svelte';
	import VmBootLogTab from '#lib/components/vms/VmBootLogTab.svelte';
	import VmDetailSummaryTab from '#lib/components/vms/VmDetailSummaryTab.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import { Activity } from 'lucide-svelte';
	import { reportedPowerLabel } from '#lib/webui/vm-detail-power.ts';
	import { taskStatusTone } from '#lib/webui/detail-presentation.ts';
	import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';
	import type { InfrastructureEvent, VmSnapshotItem } from '#lib/bff/types.ts';

	interface Props {
		detail: VmDetailModel;
		consoleLoading: boolean;
		liveConsoleUrl: string | undefined;
		liveConsoleToken: string | undefined;
		liveConsoleExpiresAt: string | undefined;
		VmConsoleComponent: typeof import('#lib/components/vms/VmConsole.svelte').default | null;
		getConsoleUrl: () => Promise<{ url: string; token: string }>;
		bootLog: string;
		bootLogLoading: boolean;
		snapshots: VmSnapshotItem[];
		snapshotsLoading: boolean;
		snapshotsError: string | null;
		onRefreshSnapshots?: () => void | Promise<void>;
		events: InfrastructureEvent[];
		eventsLoading: boolean;
		eventsError: string | null;
		onEnroll: () => void;
	}

	let {
		detail,
		consoleLoading,
		liveConsoleUrl,
		liveConsoleToken,
		liveConsoleExpiresAt,
		VmConsoleComponent,
		getConsoleUrl,
		bootLog,
		bootLogLoading,
		snapshots,
		snapshotsLoading,
		snapshotsError,
		onRefreshSnapshots,
		events,
		eventsLoading,
		eventsError,
		onEnroll
	}: Props = $props();

	const configProperties = $derived(
		detail.configuration.map((item) => {
			if (item.label === 'Instance ID') {
				return detail.summary.vm_id ? { ...item, copyLabel: 'Instance ID' } : { ...item };
			}
			if (item.label === 'Host ID' && detail.summary.node_id) {
				return { ...item, href: `/nodes/${detail.summary.node_id}`, copyLabel: 'Host ID' };
			}
			return { ...item };
		})
	);

	const recentTaskTimeline = $derived(
		detail.recent_tasks.map((task) => ({ ...task, tone: taskStatusTone(task.status) }))
	);
</script>

<div style:display={detail.currentTab === 'console' ? 'block' : 'none'}>
	<VmConsoleTab
		vmId={detail.summary.vm_id}
		{consoleLoading}
		{liveConsoleUrl}
		{liveConsoleToken}
		{VmConsoleComponent}
		running={(detail.summary.observed_power_state ?? '').toLowerCase() === 'running'}
		consoleExpiresAt={liveConsoleExpiresAt}
		{getConsoleUrl}
	/>
</div>
{#if detail.currentTab === 'boot-log'}
	<VmBootLogTab {bootLogLoading} {bootLog} />
{:else if detail.currentTab === 'snapshots'}
	<VmSnapshots
		vmId={detail.summary.vm_id}
		desiredGeneration={detail.summary.desired_generation}
		{snapshots}
		loading={snapshotsLoading}
		error={snapshotsError}
		{onRefreshSnapshots}
	/>
{:else if detail.currentTab === 'events'}
	<VmTasksTab {eventsLoading} {eventsError} {events} />
{:else if detail.currentTab === 'configuration'}
	<SectionCard title="Instance configuration" icon={Activity}>
		<PropertyGrid properties={configProperties} columns={2} />
	</SectionCard>
{:else if detail.currentTab === 'tasks'}
	<SectionCard title="Instance tasks" icon={Activity}>
		<TaskTimeline tasks={recentTaskTimeline} />
	</SectionCard>
{:else if detail.currentTab === 'metrics'}
	<VmMetricsTab
		cpu={detail.summary.cpu}
		memory={detail.summary.memory}
		powerState={reportedPowerLabel(detail.summary)}
		health={detail.summary.health}
		attachedVolumes={detail.summary.attached_volumes ?? []}
		attachedNics={detail.summary.attached_nics ?? []}
	/>
	<GuestAgentCard
		vmId={detail.summary.vm_id}
		vmName={detail.summary.name}
		{onEnroll}
	/>
	<GuestFilesystemsCard vmId={detail.summary.vm_id} />
	<GuestChecksCard vmId={detail.summary.vm_id} />
	<GuestProcessesCard vmId={detail.summary.vm_id} />
	<TargetMonitoringPanel
		targetKind="vm"
		targetId={detail.summary.vm_id}
		metricIds={[
			'vm.cpu.cores_used',
			'vm.memory.host_accounted_bytes',
			'vm.memory.guest_available_bytes',
			'vm.block.read_bytes_total',
			'vm.block.write_bytes_total',
			'vm.net.rx_bytes_total',
			'vm.net.tx_bytes_total',
			'vm.guest.cpu.utilization_ratio',
			'vm.guest.load1',
			'vm.guest.uptime_seconds'
		]}
	/>
{:else if detail.currentTab === 'summary'}
	<VmDetailSummaryTab
		vmId={detail.summary.vm_id}
		name={detail.summary.name}
		nodeId={detail.summary.node_id}
		desiredPowerState={detail.summary.desired_power_state}
		powerState={reportedPowerLabel(detail.summary)}
		observedPowerState={detail.summary.observed_power_state}
		powerStateSource={detail.summary.power_state_source}
		health={detail.summary.health}
		cpu={detail.summary.cpu}
		memory={detail.summary.memory}
		volumes={detail.summary.attached_volumes ?? []}
		nics={detail.summary.attached_nics ?? []}
		recentTasks={detail.recent_tasks}
		snapshotCount={detail.summary.snapshot_count ?? 0}
	/>
{/if}
