import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

import { buildVmsLoad } from './vms-load';
import { clearCache } from '#lib/stores/api-cache.svelte.ts';

vi.mock('#lib/bff/vms.ts', () => ({
	listVms: vi.fn()
}));

import { listVms } from '#lib/bff/vms.ts';

describe('buildVmsLoad', () => {
	beforeEach(() => {
		clearCache();
		vi.mocked(listVms).mockReset();
	});

	it('returns ready state with VMs', async () => {
		const mockedListVms = vi.mocked(listVms);
		mockedListVms.mockResolvedValue({
			items: [
				{
					vm_id: 'vm-1',
					name: 'test-vm',
					node_id: 'node-1',
					power_state: 'running',
					health: 'healthy',
					cpu: '2',
					memory: '4 GiB',
					volume_count: 1,
					nic_count: 1,
					last_task: 'created'
				}
			],
			filters: { applied: {} },
			page: { page: 1, page_size: 50, total_items: 1 }
		});

		const searchParams = new URL('http://localhost/vms').searchParams;
		const result = await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(result.state).toBe('ready');
		expect(result.items).toHaveLength(1);
		expect(result.page.page).toBe(1);
	});

	it('returns error state when listVms throws', async () => {
		const mockedListVms = vi.mocked(listVms);
		mockedListVms.mockRejectedValue(new Error('BFF down'));

		const searchParams = new URL('http://localhost/vms').searchParams;
		const result = await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(result.state).toBe('error');
		expect(result.items).toHaveLength(0);
	});

	it('passes filters through to listVms', async () => {
		const mockedListVms = vi.mocked(listVms);
		mockedListVms.mockResolvedValue({
			items: [],
			filters: { applied: { powerState: 'running' } },
			page: { page: 2, page_size: 50, total_items: 60 }
		});

		const searchParams = new URL('http://localhost/vms?page=2&powerState=running&query=api').searchParams;
		const result = await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(mockedListVms).toHaveBeenCalledWith(
			expect.objectContaining({
				page: 2,
				filters: expect.objectContaining({ powerState: 'running', query: 'api' })
			}),
			'token-123'
		);
		expect(result.page.page).toBe(2);
	});

	it('passes allowlisted sort and filters, including nodeId', async () => {
		const mockedListVms = vi.mocked(listVms);
		mockedListVms.mockResolvedValue({
			items: [],
			filters: { applied: { powerState: 'crashed', health: 'warning', nodeId: 'node-7', query: 'api' } },
			page: { page: 1, page_size: 50, total_items: 0 },
			sort: { field: 'cpu', direction: 'desc' }
		});

		const searchParams = new URL(
			'http://localhost/vms?query=%20api%20&powerState=Crashed&health=warning&nodeId=node-7&sort=cpu&dir=desc'
		).searchParams;
		const result = await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(mockedListVms).toHaveBeenCalledWith(
			{
				page: 1,
				page_size: 50,
				filters: { query: 'api', powerState: 'crashed', health: 'warning', nodeId: 'node-7' },
				sort: { field: 'cpu', direction: 'desc' }
			},
			'token-123'
		);
		expect(result.sort).toEqual({ field: 'cpu', direction: 'desc' });
	});

	it('passes the label filter through to listVms', async () => {
		const mockedListVms = vi.mocked(listVms);
		mockedListVms.mockResolvedValue({
			items: [],
			filters: { applied: { label: 'env=prod' } },
			page: { page: 1, page_size: 50, total_items: 0 }
		});

		const searchParams = new URL('http://localhost/vms?label=env%3Dprod').searchParams;
		await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(mockedListVms).toHaveBeenCalledWith(
			expect.objectContaining({ filters: { label: 'env=prod' } }),
			'token-123'
		);
	});

	it('normalizes malformed page and unsupported filter/sort URL values', async () => {
		const mockedListVms = vi.mocked(listVms);
		mockedListVms.mockResolvedValue({
			items: [],
			filters: { applied: {} },
			page: { page: 1, page_size: 50, total_items: 0 }
		});

		const searchParams = new URL(
			'http://localhost/vms?page=-2&powerState=bogus&health=all&sort=password&dir=sideways'
		).searchParams;
		const result = await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(mockedListVms).toHaveBeenCalledWith(
			{
				page: 1,
				page_size: 50,
				filters: {},
				sort: { field: 'vm_id', direction: 'asc' }
			},
			'token-123'
		);
		expect(result.page).toEqual({ page: 1, pageSize: 50, totalItems: 0, totalPages: 1 });
	});

	it('recovers to the last page when the requested page is past the dataset', async () => {
		const mockedListVms = vi.mocked(listVms);
		const vm = {
			vm_id: 'vm-100',
			name: 'last-vm',
			node_id: 'node-1',
			power_state: 'running',
			health: 'healthy',
			cpu: '2',
			memory: '4 GiB',
			volume_count: 1,
			nic_count: 1,
			last_task: 'created'
		};
		mockedListVms
			.mockResolvedValueOnce({
				items: [],
				filters: { applied: {} },
				page: { page: 3, page_size: 50, total_items: 100, total_pages: 2 }
			})
			.mockResolvedValueOnce({
				items: [vm],
				filters: { applied: {} },
				page: { page: 2, page_size: 50, total_items: 100, total_pages: 2 }
			});

		const searchParams = new URL('http://localhost/vms?page=3').searchParams;
		const result = await buildVmsLoad({ searchParams, token: 'token-123' });

		expect(mockedListVms).toHaveBeenCalledTimes(2);
		expect(mockedListVms.mock.calls.map((call) => call[0].page)).toEqual([3, 2]);
		expect(result.state).toBe('ready');
		expect(result.items[0].vm_id).toBe('vm-100');
		expect(result.page).toEqual({ page: 2, pageSize: 50, totalItems: 100, totalPages: 2 });
	});
});
