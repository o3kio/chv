import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getVolume } from '#lib/bff/volumes.ts';
import type { VolumeSummary, RelatedTask } from '#lib/bff/types.ts';
import { readOnlyPresentation, resolveDetailTab } from '#lib/webui/detail-presentation.ts';
import { VALID_VOLUME_TABS } from '#lib/webui/volume-detail-view.ts';
import { formatDiskQos } from '#lib/webui/disk-qos.ts';
import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';

export type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';

function buildSections(summary: VolumeSummary | null): { id: string; label: string; count?: number }[] {
	const taskCount = summary?.recent_tasks?.length ?? 0;
	return [
		{ id: 'summary', label: 'Summary' },
		{ id: 'configuration', label: 'Configuration' },
		{ id: 'monitoring', label: 'Monitoring' },
		{ id: 'tasks', label: 'Tasks', count: taskCount },
		{ id: 'events', label: 'Events' }
	];
}

function buildConfiguration(
	summary: VolumeSummary
): Array<{ label: string; value: string; subtext?: string }> {
	const readOnly = readOnlyPresentation(summary.read_only);
	return [
		{ label: 'Volume ID', value: summary.volume_id },
		{ label: 'Name', value: summary.name },
		{ label: 'Host ID', value: summary.node_id },
		{ label: 'Size', value: summary.size },
		{ label: 'Status', value: summary.status },
		{ label: 'Health', value: summary.health },
		{ label: 'Volume kind', value: summary.volume_kind },
		{ label: 'Storage class', value: summary.storage_class },
		{ label: 'Device', value: summary.device_name },
		{ label: 'Read only', ...readOnly },
		{
			label: 'Disk QoS',
			value: formatDiskQos(summary.qos),
			subtext:
				'Cloud Hypervisor per-disk token buckets; changes for an attached disk apply only after detach/re-attach or VM recreation/new attachment.'
		},
		{ label: 'Attached instance', value: summary.attached_vm_name || summary.attached_vm_id || '' }
	];
}

function buildDetailModel(summary: VolumeSummary | null, currentTab: string): VolumeDetailModel {
	if (!summary) {
		return {
			state: 'empty',
			currentTab,
			summary: {
				volume_id: '',
				name: '',
				node_id: '',
				size: '',
				status: '',
				desired_generation: 0,
				health: '',
				attached_vm_id: '',
				attached_vm_name: '',
				device_name: '',
				volume_kind: '',
				storage_class: ''
			},
			sections: buildSections(null),
			recent_tasks: [],
			configuration: []
		};
	}

	return {
		state: 'ready',
		currentTab,
		summary: {
			volume_id: summary.volume_id,
			name: summary.name,
			node_id: summary.node_id,
			size: summary.size,
			capacity_bytes: summary.capacity_bytes,
			status: summary.status,
			desired_generation: summary.desired_generation,
			health: summary.health,
			attached_vm_id: summary.attached_vm_id,
			attached_vm_name: summary.attached_vm_name,
			device_name: summary.device_name,
			read_only: summary.read_only,
			volume_kind: summary.volume_kind,
			storage_class: summary.storage_class,
			last_task: summary.last_task,
			qos: summary.qos ?? null
		},
		sections: buildSections(summary),
		recent_tasks: summary.recent_tasks ?? [],
		configuration: buildConfiguration(summary)
	};
}

export const load: PageLoad = async ({ params, url }) => {
	const token = getStoredToken() ?? undefined;
	const currentTab = resolveDetailTab(url.searchParams.get('tab'), VALID_VOLUME_TABS);
	try {
		const res = await getVolume({ volume_id: params.id }, token);
		const detail = buildDetailModel(res.summary ?? null, currentTab);
		return { detail, requestedVolumeId: params.id };
	} catch {
		const detail: VolumeDetailModel = {
			state: 'error',
			currentTab,
			summary: {
				volume_id: params.id,
				name: '',
				node_id: '',
				size: '',
				status: '',
				desired_generation: 0,
				health: '',
				attached_vm_id: '',
				attached_vm_name: ''
			},
			sections: buildSections(null),
			recent_tasks: [],
			configuration: []
		};
		return { detail, requestedVolumeId: params.id };
	}
};
