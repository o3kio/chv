import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VolumeDetailContent from './VolumeDetailContent.svelte';
import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';

const STATUS_TASKS: VolumeDetailModel['recent_tasks'] = [
	{
		task_id: 'task-rejected',
		status: 'Rejected',
		summary: 'Rejected operation',
		operation: 'AttachVolume',
		started_unix_ms: 1,
		error_code: 'POLICY_REJECTED'
	},
	{
		task_id: 'task-retry',
		status: 'RetryPending',
		summary: 'Retry operation',
		operation: 'AttachVolume',
		started_unix_ms: 2
	},
	{
		task_id: 'task-awaiting',
		status: 'AwaitingOperatorInput',
		summary: 'Awaiting operation',
		operation: 'AttachVolume',
		started_unix_ms: 3
	},
	{
		task_id: 'task-succeeded',
		status: 'Succeeded',
		summary: 'Completed operation',
		operation: 'AttachVolume',
		started_unix_ms: 4
	}
];

function makeDetail(currentTab = 'tasks'): VolumeDetailModel {
	return {
		state: 'ready',
		currentTab,
		summary: {
			volume_id: 'vol-1',
			name: 'root-volume',
			node_id: 'node-1',
			size: '20 GiB',
			status: 'Attached',
			desired_generation: 2,
			health: 'healthy',
			attached_vm_id: 'vm-1',
			attached_vm_name: 'web-server',
			device_name: 'vda',
			read_only: false,
			volume_kind: 'localdisk',
			storage_class: 'local',
			last_task: 'volume-attached'
		},
		sections: [{ id: 'summary', label: 'Summary' }],
		recent_tasks: STATUS_TASKS,
		configuration: []
	};
}

describe('VolumeDetailContent', () => {
	afterEach(() => cleanup());

	it('tones volume task timeline badges with the shared task vocabulary', () => {
		render(VolumeDetailContent, { props: { detail: makeDetail() } });

		const section = screen.getByText('Volume tasks').closest('section')!;
		expect(within(section).getByText('Rejected').getAttribute('data-tone')).toBe('failed');
		expect(within(section).getByText('RetryPending').getAttribute('data-tone')).toBe('warning');
		expect(
			within(section).getByText('AwaitingOperatorInput').getAttribute('data-tone')
		).toBe('warning');
		expect(within(section).getByText('Succeeded').getAttribute('data-tone')).toBe('healthy');
	});
});
