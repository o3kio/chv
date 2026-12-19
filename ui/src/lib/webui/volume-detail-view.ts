import type { RelatedTask } from '#lib/bff/types.ts';
import type { ShellTone } from '#lib/shell/app-shell.ts';

type VolumeSummaryView = {
	status: string;
	health: string;
	size: string;
	node_id: string;
	attached_vm_name: string;
	attached_vm_id: string;
	device_name?: string;
	read_only?: boolean;
	storage_class?: string;
};

type VolumeConfiguration = { label: string; value: string };

export function normalizeTone(status: string): ShellTone {
	const value = status.toLowerCase();
	if (['attached', 'healthy', 'ready', 'active', 'online'].includes(value)) return 'healthy';
	if (
		['warning', 'maintenance', 'attaching', 'detaching', 'resizing', 'available'].includes(value)
	) {
		return 'warning';
	}
	if (['degraded', 'offline'].includes(value)) return 'degraded';
	// 'deleting' rides the failed tone, mirroring the VM detail page's
	// vocabulary: the read path COALESCEs desired_status first, so a
	// tombstoned volume surfaces as 'Deleting' with no extra work.
	if (['failed', 'error', 'critical', 'deleting'].includes(value)) return 'failed';
	return 'unknown';
}

function propertyTone(status: string): 'healthy' | 'warning' | 'degraded' | 'failed' | 'neutral' {
	const tone = normalizeTone(status);
	return tone === 'unknown' ? 'neutral' : tone;
}

export function buildVolumeDetailView(
	summary: VolumeSummaryView,
	configuration: VolumeConfiguration[],
	recentTasks: RelatedTask[]
) {
	return {
		postureProps: [
			{ label: 'Status', value: summary.status, tone: propertyTone(summary.status) },
			{ label: 'Health', value: summary.health, tone: propertyTone(summary.health) },
			{ label: 'Size', value: summary.size },
			{ label: 'Host', value: summary.node_id }
		],
		attachmentProps: [
			{
				label: 'Attached instance',
				value: summary.attached_vm_name || '-',
				subtext: summary.attached_vm_id || 'None'
			},
			{ label: 'Device', value: summary.device_name || 'N/A' },
			{ label: 'Read only', value: summary.read_only ? 'Yes' : 'No' },
			{ label: 'Storage class', value: summary.storage_class || '—' }
		],
		configProps: configuration.map((item) => ({ label: item.label, value: item.value })),
		timelineTasks: recentTasks.map((task) => ({
			...task,
			tone: normalizeTone(task.status)
		}))
	};
}
