import { describe, expect, it, vi } from 'vitest';
import type { ListVolumesResponse, VolumeListItem } from '#lib/bff/types.ts';
import {
	buildOnlineResizeVolumePayload,
	buildResizeVolumePayload,
	collectAllVolumePages,
	formatAttachedDiskQos,
	validateAddDiskInput,
	DISK_SERIAL_BY_ID_PREFIX,
	DISK_SERIAL_GUEST_NOTE,
	diskSerialPresentation,
	evaluateAttachedDiskOnlineResize,
	evaluateAttachedDiskResize,
	onlineResizeAffordanceVisible,
	VOLUME_LIST_TRUNCATED_ERROR
} from './vm-disks.ts';

function volume(volumeId: string, nodeId = 'node-1'): VolumeListItem {
	return {
		volume_id: volumeId,
		name: volumeId,
		node_id: nodeId,
		health: 'healthy',
		size: '10 GiB',
		attached_vm_id: '',
		attached_vm_name: '',
		status: 'Available',
		last_task: ''
	};
}

function page(
	items: VolumeListItem[],
	pageNumber: number,
	totalItems: number,
	totalPages?: number
): ListVolumesResponse {
	return {
		items,
		page: {
			page: pageNumber,
			page_size: 200,
			total_items: totalItems,
			...(totalPages === undefined ? {} : { total_pages: totalPages })
		},
		filters: { applied: {} }
	};
}

describe('collectAllVolumePages', () => {
	it('enumerates every declared page instead of stopping at page one', async () => {
		const fetchPage = vi.fn(async (pageNumber: number) => {
			if (pageNumber === 1) return page([volume('vol-1')], 1, 450, 3);
			if (pageNumber === 2) return page([volume('vol-2')], 2, 450, 3);
			return page([volume('vol-3')], 3, 450, 3);
		});

		const items = await collectAllVolumePages(fetchPage);

		expect(items.map((item) => item.volume_id)).toEqual(['vol-1', 'vol-2', 'vol-3']);
		expect(fetchPage).toHaveBeenCalledTimes(3);
		expect(fetchPage.mock.calls.map(([pageNumber]) => pageNumber)).toEqual([1, 2, 3]);
	});

	it('derives the page count from total_items when total_pages is absent', async () => {
		const fetchPage = vi.fn(async (pageNumber: number) =>
			pageNumber === 1
				? page([volume('vol-1')], 1, 250)
				: page([volume('vol-2')], 2, 250)
		);

		const items = await collectAllVolumePages(fetchPage);

		expect(items.map((item) => item.volume_id)).toEqual(['vol-1', 'vol-2']);
		expect(fetchPage).toHaveBeenCalledTimes(2);
	});

	it('fails loudly when pagination exceeds the safety bound', async () => {
		const fetchPage = vi.fn(async (pageNumber: number) =>
			page([volume(`vol-${pageNumber}`)], pageNumber, 1000, 5)
		);

		await expect(collectAllVolumePages(fetchPage, 2)).rejects.toThrow(
			VOLUME_LIST_TRUNCATED_ERROR
		);
		expect(fetchPage).toHaveBeenCalledTimes(2);
	});
});


describe('evaluateAttachedDiskResize', () => {
	const capable = {
		volume_id: 'vol-cap',
		name: 'data',
		size: '20.0 GiB',
		capacity_bytes: 20 * 1024 ** 3,
		device_name: 'vdb',
		read_only: false,
		health: 'healthy',
		desired_generation: 3,
		volume_kind: 'data',
		storage_class: 'local',
		image_type: 'raw',
		owner_id: 'u-operator',
		export_ref: ''
	};
	const stopped = { desiredPowerState: 'Stopped', observedPowerState: 'Stopped' };

	it('enables a stopped local raw data volume with observed capacity and generation', () => {
		expect(evaluateAttachedDiskResize(capable, stopped)).toEqual({
			enabled: true,
			reason: '',
			currentBytes: 20 * 1024 ** 3,
			expectedGeneration: 3
		});
	});

	it.each([
		['unobserved observed state', capable, { desiredPowerState: 'Stopped', observedPowerState: null }, 'state is unobserved'],
		['unknown observed state', capable, { desiredPowerState: 'Stopped', observedPowerState: 'unknown' }, 'state is unobserved'],
		['running desired state', capable, { desiredPowerState: 'Running', observedPowerState: 'Stopped' }, 'Stop the instance'],
		['paused observed state', capable, { desiredPowerState: 'Stopped', observedPowerState: 'Paused' }, 'Stop the instance'],
		['non-local class', { ...capable, storage_class: 'ceph' }, stopped, "storage class is 'ceph'"],
		['qcow2 image', { ...capable, image_type: 'qcow2' }, stopped, "image type is 'qcow2'"],
		['non-data kind', { ...capable, volume_kind: 'root' }, stopped, "volume kind is 'root'"],
		['export provenance', { ...capable, export_ref: 'nfs://export/vol' }, stopped, 'export provenance'],
		['missing owner', { ...capable, owner_id: '' }, stopped, 'owner provenance'],
		['missing capacity', { ...capable, capacity_bytes: undefined }, stopped, 'capacity'],
		['missing generation', { ...capable, desired_generation: undefined }, stopped, 'generation']
	] as const)('fails closed for %s', (_label, volume, vm, expected) => {
		const result = evaluateAttachedDiskResize(volume, vm);
		expect(result.enabled).toBe(false);
		expect(result.reason).toContain(expected);
	});

	it('builds the growth payload with expected_generation and force false', () => {
		expect(buildResizeVolumePayload(' vol-cap ', 30 * 1024 ** 3, 3)).toEqual({
			volume_id: 'vol-cap',
			action: 'resize',
			force: false,
			resize_bytes: 30 * 1024 ** 3,
			expected_generation: 3
		});
	});
});

describe('online attached disk resize (#1203)', () => {
	const onlineReady = {
		volume_id: 'vol-online',
		capacity_bytes: 20 * 1024 ** 3,
		desired_generation: 7,
		volume_kind: 'data',
		storage_class: 'local',
		image_type: 'raw',
		owner_id: 'u-operator',
		export_ref: '',
		attachment_id: 'disk-online-1',
		resize_operation_id: null,
		resize_to_bytes: null,
		online_resize_gate: {
			capability: true,
			capability_name: 'online-volume-resize',
			authority_mode: 'core-managed',
			core_managed_authority: true,
			scope_eligible: true,
			vm_running: true,
			pending_resize: false,
			supported: true,
			refusal_reason: null
		}
	};

	it('hides the affordance when durable capability is absent', () => {
		expect(onlineResizeAffordanceVisible({ ...onlineReady, online_resize_gate: null })).toBe(false);
		expect(
			onlineResizeAffordanceVisible({
				...onlineReady,
				online_resize_gate: { ...onlineReady.online_resize_gate, capability: false }
			})
		).toBe(false);
	});

	it('enables only a fully qualified running-VM disk and returns durable attachment identity', () => {
		expect(onlineResizeAffordanceVisible(onlineReady)).toBe(true);
		expect(evaluateAttachedDiskOnlineResize(onlineReady)).toEqual({
			enabled: true,
			reason: '',
			currentBytes: 20 * 1024 ** 3,
			expectedGeneration: 7,
			attachmentId: 'disk-online-1'
		});
		expect(
			evaluateAttachedDiskOnlineResize({ ...onlineReady, image_type: ' raw ' }).enabled
		).toBe(true);
	});

	it.each([
		['missing capability', { ...onlineReady, online_resize_gate: null }, 'online-volume-resize'],
		[
			'pending marker',
			{ ...onlineReady, resize_operation_id: 'op-resize-1' },
			'already pending'
		],
		[
			'pending gate flag',
			{
				...onlineReady,
				online_resize_gate: { ...onlineReady.online_resize_gate, pending_resize: true, supported: false }
			},
			'already pending'
		],
		[
			'unsupported gate',
			{
				...onlineReady,
				online_resize_gate: {
					...onlineReady.online_resize_gate,
					supported: false,
					refusal_reason: 'refused by server gate'
				}
			},
			'refused by server gate'
		],
		[
			'legacy pointer-only attachment',
			{ ...onlineReady, attachment_id: 'vol-online' },
			'distinct from the volume ID'
		],
		[
			'missing durable attachment',
			{ ...onlineReady, attachment_id: null },
			'durable attachment_id'
		],
		['non-local class', { ...onlineReady, storage_class: 'ceph' }, "storage class is 'ceph'"],
		['non-raw image', { ...onlineReady, image_type: 'qcow2' }, "image type is 'qcow2'"],
		['empty image', { ...onlineReady, image_type: '' }, "image type is 'unknown'"],
		['whitespace image', { ...onlineReady, image_type: '   ' }, "image type is 'unknown'"],
		['non-data kind', { ...onlineReady, volume_kind: 'root' }, "volume kind is 'root'"],
		['export provenance', { ...onlineReady, export_ref: 'export-1' }, 'export provenance'],
		['missing owner', { ...onlineReady, owner_id: '' }, 'owner provenance'],
		['whitespace-padded owner', { ...onlineReady, owner_id: ' u-operator ' }, 'owner provenance'],
		['missing capacity', { ...onlineReady, capacity_bytes: undefined }, 'capacity'],
		['missing generation', { ...onlineReady, desired_generation: undefined }, 'generation']
	] as const)('fails closed for %s', (_label, volume, expected) => {
		const result = evaluateAttachedDiskOnlineResize(volume);
		expect(result.enabled).toBe(false);
		expect(result.reason).toContain(expected);
		expect(result.attachmentId).toBeNull();
	});

	it('builds explicit online payload with durable attachment_id', () => {
		expect(buildOnlineResizeVolumePayload(' vol-online ', 30 * 1024 ** 3, 7, ' disk-online-1 ')).toEqual({
			volume_id: 'vol-online',
			action: 'resize',
			force: false,
			resize_bytes: 30 * 1024 ** 3,
			expected_generation: 7,
			online: true,
			attachment_id: 'disk-online-1'
		});
	});
});


describe('diskSerialPresentation', () => {
	it('shows the read-only serial and Linux by-id path hint', () => {
		expect(diskSerialPresentation('chv0123456789abcde')).toEqual({
			serial: 'chv0123456789abcde',
			byIdPath: '/dev/disk/by-id/virtio-chv0123456789abcde'
		});
		expect(DISK_SERIAL_BY_ID_PREFIX).toBe('/dev/disk/by-id/virtio-');
		expect(DISK_SERIAL_GUEST_NOTE).toContain('/dev/disk/by-id/virtio-<serial>');
		expect(DISK_SERIAL_GUEST_NOTE).toContain('not backfilled by stop/start or respawn');
		expect(DISK_SERIAL_GUEST_NOTE).toContain('recreation/rebuild');
	});

	it('omits missing or blank serials instead of fabricating an identity', () => {
		expect(diskSerialPresentation()).toBeNull();
		expect(diskSerialPresentation(null)).toBeNull();
		expect(diskSerialPresentation('   ')).toBeNull();
	});
});


describe('add-disk QoS (#1258)', () => {
	it('forwards configured QoS into the create-volume payload', () => {
		const result = validateAddDiskInput({
			name: 'data-disk',
			nodeId: 'node-1',
			sizeGib: 2,
			storageClass: 'local',
			qos: {
				maxBytesPerSec: '2097152',
				maxIops: '250',
				maxBytesBurst: '',
				maxIopsBurst: ''
			}
		});
		expect(result.ok).toBe(true);
		if (result.ok) {
			expect(result.payload.qos).toEqual({
				max_bytes_per_sec: 2_097_152,
				max_iops: 250
			});
		}
	});

	it('refuses an orphan burst before any create request', () => {
		const result = validateAddDiskInput({
			name: 'data-disk',
			nodeId: 'node-1',
			sizeGib: 2,
			storageClass: 'local',
			qos: {
				maxBytesPerSec: '',
				maxIops: '',
				maxBytesBurst: '1024',
				maxIopsBurst: ''
			}
		});
		expect(result.ok).toBe(false);
		if (!result.ok) {
			expect(result.errors.maxBytesBurst).toMatch(/requires max bandwidth/);
		}
	});

	it('shows configured QoS read-only for attached disk rows', () => {
		expect(formatAttachedDiskQos({ max_iops: 500, max_iops_burst: 100 })).toBe(
			'500 IOPS (burst 100 IOPS)'
		);
		expect(formatAttachedDiskQos(null)).toBe('Not configured');
	});
});
