import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VolumeSummaryPanel from './VolumeSummaryPanel.svelte';
import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';

function detail(recentTasks: VolumeDetailModel['recent_tasks']): VolumeDetailModel {
	return {
		state: 'ready',
		currentTab: 'summary',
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
		recent_tasks: recentTasks,
		configuration: []
	};
}

describe('VolumeSummaryPanel', () => {
	afterEach(() => cleanup());

	it('shows RetryPending and AwaitingOperatorInput tasks as active operations', async () => {
		const { rerender } = render(VolumeSummaryPanel, {
			props: {
				detail: detail([
					{
						task_id: 'task-1',
						status: 'RetryPending',
						summary: 'Attach volume',
						operation: 'AttachVolume',
						started_unix_ms: 1
					}
				])
			}
		});
		const summaryCard = screen.getByText('Volume summary').closest('section')!;
		expect(within(summaryCard).getByText('Attach volume (RetryPending)')).toBeTruthy();

		await rerender({
			detail: detail([
				{
					task_id: 'task-2',
					status: 'AwaitingOperatorInput',
					summary: 'Resize volume',
					operation: 'ResizeVolume',
					started_unix_ms: 2
				}
			])
		});
		expect(within(summaryCard).getByText('Resize volume (AwaitingOperatorInput)')).toBeTruthy();
	});
});
