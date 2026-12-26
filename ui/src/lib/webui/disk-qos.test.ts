import { describe, expect, it } from 'vitest';

import {
	DISK_QOS_BACKEND_NOTE,
	DISK_QOS_LIVE_CHANGE_NOTE,
	buildDiskQosPayload,
	buildUpdateVolumeQosPayload,
	diskQosFormFrom,
	emptyDiskQosForm,
	formatDiskQos,
	validateDiskQosForm
} from './disk-qos.ts';

describe('disk-qos form helpers (#1258)', () => {
	it('treats blank fields as unconfigured', () => {
		const empty = emptyDiskQosForm();
		expect(validateDiskQosForm(empty)).toEqual({});
		expect(buildDiskQosPayload(empty)).toBeNull();
		expect(formatDiskQos(null)).toBe('Not configured');
		expect(formatDiskQos({})).toBe('Not configured');
	});

	it('builds the wire object with only the configured positive fields', () => {
		expect(
			buildDiskQosPayload({
				maxBytesPerSec: '1048576',
				maxIops: ' 500 ',
				maxBytesBurst: '2097152',
				maxIopsBurst: ''
			})
		).toEqual({
			max_bytes_per_sec: 1_048_576,
			max_iops: 500,
			max_bytes_burst: 2_097_152
		});
	});

	it('refuses non-positive, non-integer, and orphan burst values', () => {
		expect(validateDiskQosForm({ ...emptyDiskQosForm(), maxBytesPerSec: '0' })).toEqual({
			maxBytesPerSec: 'Must be a positive whole number'
		});
		expect(validateDiskQosForm({ ...emptyDiskQosForm(), maxIops: '-1' })).toEqual({
			maxIops: 'Must be a positive whole number'
		});
		expect(validateDiskQosForm({ ...emptyDiskQosForm(), maxIops: '1.5' })).toEqual({
			maxIops: 'Must be a positive whole number'
		});
		expect(validateDiskQosForm({ ...emptyDiskQosForm(), maxBytesBurst: '1024' })).toEqual({
			maxBytesBurst: 'Bandwidth burst requires max bandwidth'
		});
		expect(validateDiskQosForm({ ...emptyDiskQosForm(), maxIopsBurst: '10' })).toEqual({
			maxIopsBurst: 'IOPS burst requires max IOPS'
		});
		expect(() => buildDiskQosPayload({ ...emptyDiskQosForm(), maxIopsBurst: '10' })).toThrow(
			'invalid disk QoS'
		);
	});

	it('round-trips an existing QoS summary into form values', () => {
		expect(
			diskQosFormFrom({
				max_bytes_per_sec: 1048576,
				max_iops: 500,
				max_bytes_burst: 2097152,
				max_iops_burst: 100
			})
		).toEqual({
			maxBytesPerSec: '1048576',
			maxIops: '500',
			maxBytesBurst: '2097152',
			maxIopsBurst: '100'
		});
		expect(diskQosFormFrom(null)).toEqual(emptyDiskQosForm());
	});

	it('builds the audited update_qos payload without a force field', () => {
		expect(buildUpdateVolumeQosPayload(' vol-1 ', { max_iops: 500 }, 3)).toEqual({
			volume_id: 'vol-1',
			action: 'update_qos',
			qos: { max_iops: 500 },
			expected_generation: 3
		});
		expect(buildUpdateVolumeQosPayload('vol-1', null)).toEqual({
			volume_id: 'vol-1',
			action: 'update_qos',
			qos: null
		});
		expect('force' in buildUpdateVolumeQosPayload('vol-1', null)).toBe(false);
	});

	it('formats configured QoS read-only with units', () => {
		expect(
			formatDiskQos({
				max_bytes_per_sec: 1048576,
				max_iops: 500,
				max_bytes_burst: 2097152,
				max_iops_burst: 100
			})
		).toBe('1 MiB/s (burst 2 MiB), 500 IOPS (burst 100 IOPS)');
		expect(formatDiskQos({ max_bytes_per_sec: 2048 })).toBe('2 KiB/s');
	});

	it('states the backend and no-live-change contract honestly', () => {
		expect(DISK_QOS_LIVE_CHANGE_NOTE).toContain('created or newly attached');
		expect(DISK_QOS_LIVE_CHANGE_NOTE).toContain('detach/re-attach or VM recreation/new attachment');
		expect(DISK_QOS_LIVE_CHANGE_NOTE).toContain('never live');
		expect(DISK_QOS_LIVE_CHANGE_NOTE).not.toContain('next boot');
		expect(DISK_QOS_BACKEND_NOTE).toContain('Cloud Hypervisor per-disk token buckets');
		expect(DISK_QOS_BACKEND_NOTE).toContain('not cgroups');
	});

	it('accepts cleared nullish and numeric input values safely', () => {
		expect(
			validateDiskQosForm({
				...emptyDiskQosForm(),
				maxBytesPerSec: null as unknown as string,
				maxIops: undefined as unknown as string
			})
		).toEqual({});
		expect(
			buildDiskQosPayload({
				...emptyDiskQosForm(),
				maxBytesPerSec: null as unknown as string,
				maxIops: undefined as unknown as string
			})
		).toBeNull();
		expect(
			buildDiskQosPayload({
				...emptyDiskQosForm(),
				maxBytesPerSec: 1_048_576 as unknown as string,
				maxIops: 500 as unknown as string
			})
		).toEqual({ max_bytes_per_sec: 1_048_576, max_iops: 500 });
		expect(
			validateDiskQosForm({
				...emptyDiskQosForm(),
				maxIops: 0 as unknown as string
			})
		).toEqual({ maxIops: 'Must be a positive whole number' });
	});
});
