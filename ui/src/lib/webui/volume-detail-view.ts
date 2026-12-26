import type { RelatedTask } from '#lib/bff/types.ts';
import type { ShellTone } from '#lib/shell/app-shell.ts';
import {
	healthPresentation,
	readOnlyPresentation,
	taskStatusTone
} from './detail-presentation.ts';
import type { DiskQos } from '#lib/bff/types.ts';
import { formatDiskQos } from './disk-qos.ts';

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
	qos?: DiskQos | null;
};

type VolumeConfiguration = { label: string; value: string; subtext?: string };

export const VALID_VOLUME_TABS = [
	'summary',
	'configuration',
	'monitoring',
	'tasks',
	'events'
] as const;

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

function text(value: string | null | undefined): string | null {
	const trimmed = value?.trim();
	return trimmed ? trimmed : null;
}

export function buildVolumeDetailView(
	summary: VolumeSummaryView,
	configuration: VolumeConfiguration[],
	recentTasks: RelatedTask[]
) {
	const health = healthPresentation(
		summary.health,
		'No volume health signal was supplied; health is not inferred from attachment or lifecycle status.'
	);
	const attached = Boolean(text(summary.attached_vm_id) || text(summary.attached_vm_name));
	const attachedName = text(summary.attached_vm_name) || text(summary.attached_vm_id) || 'Not available';
	const readOnly = readOnlyPresentation(summary.read_only);

	return {
		postureProps: [
			{
				label: 'Status',
				value: text(summary.status) ?? 'Not observed',
				tone: text(summary.status) ? propertyTone(summary.status) : 'neutral',
				...(text(summary.status)
					? {}
					: { subtext: 'No lifecycle status was supplied by the control plane.' })
			},
			{
				label: 'Health',
				value: health.value,
				tone: health.rowTone,
				subtext:
					health.subtext ??
					'Reported volume health signal; never inferred from attachment state.'
			},
			{
				label: 'Size (allocated)',
				value: text(summary.size) ?? 'Not available',
				...(text(summary.size)
					? { subtext: 'Configured allocation; utilization is not supplied for volumes.' }
					: { subtext: 'Configured volume size was not supplied.' })
			},
			text(summary.node_id)
				? {
						label: 'Host',
						value: summary.node_id,
						href: `/nodes/${summary.node_id}`,
						copyLabel: 'Host ID'
					}
				: {
						label: 'Host',
						value: 'Not available',
						subtext: 'Host placement was not supplied for this volume.'
					}
		],
		attachmentProps: [
			attached
				? {
						label: 'Attached instance',
						value: attachedName,
						...(text(summary.attached_vm_id)
							? {
									href: `/vms/${summary.attached_vm_id}`,
									copyLabel: 'Instance ID',
									copyValue: summary.attached_vm_id
								}
							: { subtext: 'Instance ID was not supplied for this attachment.' })
					}
				: {
						label: 'Attached instance',
						value: 'Not attached',
						subtext: 'No instance attachment is reported for this volume.'
					},
			{
				label: 'Device',
				value: text(summary.device_name) ?? 'Not observed',
				...(text(summary.device_name)
					? {}
					: {
							subtext: attached
								? 'No device assignment was reported for this attachment.'
								: 'No device assignment is reported while the volume is unattached.'
						})
			},
			{ label: 'Read only', ...readOnly },
			{
				label: 'Storage class',
				value: text(summary.storage_class) ?? 'Not available',
				...(text(summary.storage_class)
					? {}
					: { subtext: 'Storage class was not supplied for this volume.' })
			},
			...(summary.qos !== undefined
				? [
						{
							label: 'Disk QoS',
							value: formatDiskQos(summary.qos),
							subtext:
								'Cloud Hypervisor per-disk token buckets; changes for an attached disk apply only after detach/re-attach or VM recreation/new attachment.'
						}
					]
				: [])
		],
		configProps: configuration.map((item) => {
			const value = text(item.value) ?? 'Not available';
			const prop: {
				label: string;
				value: string;
				subtext?: string;
				copyLabel?: string;
				href?: string;
			} = { label: item.label, value };
			if (item.subtext?.trim()) {
				prop.subtext = item.subtext;
			} else if (!text(item.value)) {
				prop.subtext = 'Not supplied by the control plane.';
			}
			if (item.label === 'Volume ID' && text(item.value)) prop.copyLabel = 'Volume ID';
			if (item.label === 'Host ID' && text(item.value)) {
				prop.href = `/nodes/${item.value}`;
				prop.copyLabel = 'Host ID';
			}
			if (item.label === 'Attached instance' && text(summary.attached_vm_id)) {
				prop.href = `/vms/${summary.attached_vm_id}`;
			}
			return prop;
		}),
		timelineTasks: recentTasks.map((task) => ({
			...task,
			tone: taskStatusTone(task.status)
		}))
	};
}
