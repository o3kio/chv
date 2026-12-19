import { describe, expect, it } from 'vitest';

import type { RelatedTask } from '#lib/bff/types.ts';
import { buildVolumeDetailView, normalizeTone } from './volume-detail-view.ts';

const summary = {
	status: 'Attached',
	health: 'healthy',
	size: '20 GiB',
	node_id: 'node-1',
	attached_vm_name: 'db-1',
	attached_vm_id: 'vm-1',
	device_name: '/dev/vdb',
	read_only: true,
	storage_class: 'fast'
};

describe('volume-detail-view', () => {
	it('maps volume health vocabulary to the existing shell tones', () => {
		expect(normalizeTone('Attached')).toBe('healthy');
		expect(normalizeTone('Resizing')).toBe('warning');
		expect(normalizeTone('Degraded')).toBe('degraded');
		expect(normalizeTone('Deleting')).toBe('failed');
		expect(normalizeTone('unrecognized')).toBe('unknown');
	});

	it('builds posture, attachment, configuration, and timeline views', () => {
		const tasks: RelatedTask[] = [
			{
				task_id: 'task-1',
				status: 'Failed',
				summary: 'resize failed',
				operation: 'volume.resize',
				started_unix_ms: 1
			}
		];
		const view = buildVolumeDetailView(
			summary,
			[{ label: 'Volume ID', value: 'vol-1' }],
			tasks
		);

		expect(view.postureProps).toEqual([
			{ label: 'Status', value: 'Attached', tone: 'healthy' },
			{ label: 'Health', value: 'healthy', tone: 'healthy' },
			{ label: 'Size', value: '20 GiB' },
			{ label: 'Host', value: 'node-1' }
		]);
		expect(view.attachmentProps).toEqual([
			{ label: 'Attached instance', value: 'db-1', subtext: 'vm-1' },
			{ label: 'Device', value: '/dev/vdb' },
			{ label: 'Read only', value: 'Yes' },
			{ label: 'Storage class', value: 'fast' }
		]);
		expect(view.configProps).toEqual([{ label: 'Volume ID', value: 'vol-1' }]);
		expect(view.timelineTasks[0]).toMatchObject({ task_id: 'task-1', tone: 'failed' });
	});

	it('keeps the existing fallback placeholders', () => {
		const view = buildVolumeDetailView(
			{
				...summary,
				attached_vm_name: '',
				attached_vm_id: '',
				device_name: '',
				read_only: false,
				storage_class: ''
			},
			[],
			[]
		);

		expect(view.attachmentProps).toEqual([
			{ label: 'Attached instance', value: '-', subtext: 'None' },
			{ label: 'Device', value: 'N/A' },
			{ label: 'Read only', value: 'No' },
			{ label: 'Storage class', value: '—' }
		]);
	});
});