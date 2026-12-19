import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

import { listNodes } from '#lib/bff/nodes.ts';
import { clearCache } from '#lib/stores/api-cache.svelte.ts';
import { buildNodesLoad, NODE_DEFAULT_SORT } from './nodes-load';

const node = (nodeId: string) => ({
	node_id: nodeId,
	name: `host-${nodeId}`,
	cluster: 'default',
	state: 'TenantReady',
	health: 'healthy',
	cpu: '16',
	memory: '64 GB',
	storage: '1 TB',
	network: '10 Gbps',
	version: 'v1.0.0',
	maintenance: false,
	active_tasks: 0,
	alerts: 0,
	hypervisor_capabilities: ['kvm']
});

describe('buildNodesLoad', () => {
	beforeEach(() => {
		clearCache();
		vi.mocked(listNodes).mockReset();
	});

	it('passes full-dataset filters, paging and sort to listNodes without client refiltering', async () => {
		vi.mocked(listNodes).mockResolvedValue({
			items: [node('node-91')],
			filters: { applied: { state: 'degraded' } },
			page: { page: 2, page_size: 50, total_items: 120, total_pages: 3 },
			sort: { field: 'cpu', direction: 'desc' }
		});
		const searchParams = new URL(
			'http://localhost/nodes?page=2&query=hv&state=Degraded&maintenance=false&sort=cpu&dir=desc'
		).searchParams;
		const result = await buildNodesLoad({ searchParams, token: 'token-1' });

		expect(listNodes).toHaveBeenCalledWith(
			{
				page: 2,
				page_size: 50,
				filters: { query: 'hv', state: 'Degraded', maintenance: 'false' },
				sort: { field: 'cpu', direction: 'desc' }
			},
			'token-1'
		);
		expect(result.items).toHaveLength(1);
		expect(result.items[0].node_id).toBe('node-91');
		expect(result.page).toEqual({ page: 2, pageSize: 50, totalItems: 120, totalPages: 3 });
		expect(result.sort).toEqual({ field: 'cpu', direction: 'desc' });
		expect(result.filters.current).toMatchObject({
			query: 'hv',
			state: 'Degraded',
			maintenance: 'false'
		});
	});

	it('normalizes malformed page/filter/sort URL state deliberately', async () => {
		vi.mocked(listNodes).mockResolvedValue({
			items: [],
			filters: { applied: {} },
			page: { page: 1, page_size: 50, total_items: 0 }
		});
		const searchParams = new URL(
			'http://localhost/nodes?page=NaN&state=bogus&maintenance=maybe&sort=evil&dir=up'
		).searchParams;
		const result = await buildNodesLoad({ searchParams, token: undefined });

		expect(listNodes).toHaveBeenCalledWith(
			{
				page: 1,
				page_size: 50,
				filters: {},
				sort: NODE_DEFAULT_SORT
			},
			undefined
		);
		expect(result.state).toBe('empty');
		expect(result.page).toEqual({ page: 1, pageSize: 50, totalItems: 0, totalPages: 1 });
		expect(result.filters.current).toEqual({});
	});

	it('recovers from a page beyond the last page after the last row is deleted', async () => {
		vi.mocked(listNodes)
			.mockResolvedValueOnce({
				items: [],
				filters: { applied: {} },
				page: { page: 3, page_size: 50, total_items: 100, total_pages: 2 }
			})
			.mockResolvedValueOnce({
				items: [node('node-100')],
				filters: { applied: {} },
				page: { page: 2, page_size: 50, total_items: 100, total_pages: 2 }
			});

		const searchParams = new URL('http://localhost/nodes?page=3').searchParams;
		const result = await buildNodesLoad({ searchParams, token: 'token-1' });

		expect(listNodes).toHaveBeenCalledTimes(2);
		expect(vi.mocked(listNodes).mock.calls.map((call) => call[0].page)).toEqual([3, 2]);
		expect(result.state).toBe('ready');
		expect(result.page).toEqual({ page: 2, pageSize: 50, totalItems: 100, totalPages: 2 });
		expect(result.items[0].node_id).toBe('node-100');
	});

	it('returns error state with safe metadata when listNodes throws', async () => {
		vi.mocked(listNodes).mockRejectedValue(new Error('BFF down'));
		const searchParams = new URL('http://localhost/nodes?page=3').searchParams;
		const result = await buildNodesLoad({ searchParams, token: 'token-1' });

		expect(result.state).toBe('error');
		expect(result.items).toEqual([]);
		expect(result.page).toEqual({ page: 1, pageSize: 50, totalItems: 0, totalPages: 1 });
		expect(result.sort).toEqual(NODE_DEFAULT_SORT);
	});
});
