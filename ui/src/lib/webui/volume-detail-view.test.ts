import { describe, expect, it } from 'vitest';

import type { RelatedTask } from '#lib/bff/types.ts';
import { buildVolumeDetailView, normalizeTone, VALID_VOLUME_TABS } from './volume-detail-view.ts';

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

	it('exposes canonical detail tabs including monitoring and events', () => {
		expect(VALID_VOLUME_TABS).toEqual([
			'summary',
			'configuration',
			'monitoring',
			'tasks',
			'events'
		]);
	});

	it('builds posture, attachment, configuration, and timeline views with real links', () => {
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
			[
				{ label: 'Volume ID', value: 'vol-1' },
				{ label: 'Host ID', value: 'node-1' },
				{ label: 'Attached instance', value: 'db-1' }
			],
			tasks
		);

		expect(view.postureProps).toEqual([
			{ label: 'Status', value: 'Attached', tone: 'healthy' },
			{
				label: 'Health',
				value: 'healthy',
				tone: 'healthy',
				subtext: 'Reported volume health signal; never inferred from attachment state.'
			},
			{
				label: 'Size (allocated)',
				value: '20 GiB',
				subtext: 'Configured allocation; utilization is not supplied for volumes.'
			},
			{ label: 'Host', value: 'node-1', href: '/nodes/node-1', copyLabel: 'Host ID' }
		]);
		expect(view.attachmentProps).toEqual([
			{
				label: 'Attached instance',
				value: 'db-1',
				href: '/vms/vm-1',
				copyLabel: 'Instance ID',
				copyValue: 'vm-1'
			},
			{ label: 'Device', value: '/dev/vdb' },
			{ label: 'Read only', value: 'Yes' },
			{ label: 'Storage class', value: 'fast' }
		]);
		expect(view.configProps).toEqual([
			{ label: 'Volume ID', value: 'vol-1', copyLabel: 'Volume ID' },
			{ label: 'Host ID', value: 'node-1', subtext: undefined, href: '/nodes/node-1', copyLabel: 'Host ID' },
			{ label: 'Attached instance', value: 'db-1', subtext: undefined, href: '/vms/vm-1' }
		]);
		expect(view.timelineTasks[0]).toMatchObject({ task_id: 'task-1', tone: 'failed' });
	});

	it('tones volume task timelines with the shared task status vocabulary', () => {
		const tasks: RelatedTask[] = [
			{
				task_id: 'task-rejected',
				status: 'Rejected',
				summary: 'Rejected attach',
				operation: 'AttachVolume',
				started_unix_ms: 1
			},
			{
				task_id: 'task-retry',
				status: 'RetryPending',
				summary: 'Retry attach',
				operation: 'AttachVolume',
				started_unix_ms: 2
			},
			{
				task_id: 'task-awaiting',
				status: 'AwaitingOperatorInput',
				summary: 'Awaiting attach',
				operation: 'AttachVolume',
				started_unix_ms: 3
			},
			{
				task_id: 'task-succeeded',
				status: 'Succeeded',
				summary: 'Attached volume',
				operation: 'AttachVolume',
				started_unix_ms: 4
			}
		];
		const view = buildVolumeDetailView(summary, [], tasks);
		expect(view.timelineTasks.map((task) => task.tone)).toEqual([
			'failed',
			'warning',
			'warning',
			'healthy'
		]);
	});

	it('labels missing volume fields honestly with source explanations', () => {
		const view = buildVolumeDetailView(
			{
				...summary,
				status: '',
				health: '',
				size: '',
				node_id: '',
				attached_vm_name: '',
				attached_vm_id: '',
				device_name: '',
				read_only: false,
				storage_class: ''
			},
			[{ label: 'Volume ID', value: '' }],
			[]
		);

		expect(view.postureProps).toEqual([
			{
				label: 'Status',
				value: 'Not observed',
				tone: 'neutral',
				subtext: 'No lifecycle status was supplied by the control plane.'
			},
			{
				label: 'Health',
				value: 'Not observed',
				tone: 'neutral',
				subtext:
					'No volume health signal was supplied; health is not inferred from attachment or lifecycle status.'
			},
			{
				label: 'Size (allocated)',
				value: 'Not available',
				subtext: 'Configured volume size was not supplied.'
			},
			{
				label: 'Host',
				value: 'Not available',
				subtext: 'Host placement was not supplied for this volume.'
			}
		]);
		expect(view.attachmentProps).toEqual([
			{
				label: 'Attached instance',
				value: 'Not attached',
				subtext: 'No instance attachment is reported for this volume.'
			},
			{
				label: 'Device',
				value: 'Not observed',
				subtext: 'No device assignment is reported while the volume is unattached.'
			},
			{ label: 'Read only', value: 'No' },
			{
				label: 'Storage class',
				value: 'Not available',
				subtext: 'Storage class was not supplied for this volume.'
			}
		]);
		expect(view.configProps).toEqual([
			{ label: 'Volume ID', value: 'Not available', subtext: 'Not supplied by the control plane.' }
		]);
	});

	it('shows configured disk QoS read-only with the detach/re-attach limitation', () => {
		const view = buildVolumeDetailView(
			{
				...summary,
				qos: {
					max_bytes_per_sec: 1_048_576,
					max_iops: 500,
					max_bytes_burst: 2_097_152
				}
			},
			[],
			[]
		);
		expect(view.attachmentProps.find((prop) => prop.label === 'Disk QoS')).toEqual({
			label: 'Disk QoS',
			value: '1 MiB/s (burst 2 MiB), 500 IOPS',
			subtext:
				'Cloud Hypervisor per-disk token buckets; changes for an attached disk apply only after detach/re-attach or VM recreation/new attachment.'
		});
	});

	it('keeps a missing read_only flag honest while preserving explicit false', () => {
		const missing = buildVolumeDetailView(
			{ ...summary, read_only: undefined },
			[],
			[]
		);
		expect(missing.attachmentProps.find((prop) => prop.label === 'Read only')).toEqual({
			label: 'Read only',
			value: 'Not available',
			subtext: 'Read-only flag was not supplied by the control plane.'
		});

		const writable = buildVolumeDetailView({ ...summary, read_only: false }, [], []);
		expect(writable.attachmentProps.find((prop) => prop.label === 'Read only')).toEqual({
			label: 'Read only',
			value: 'No'
		});
	});
});
