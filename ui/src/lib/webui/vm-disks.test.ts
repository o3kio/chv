import { describe, expect, it, vi } from 'vitest';
import type { ListVolumesResponse, VolumeListItem } from '#lib/bff/types.ts';
import {
	collectAllVolumePages,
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
