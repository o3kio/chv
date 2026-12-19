import { describe, expect, it, vi } from 'vitest';
import { load } from '../../routes/tasks/+page';

vi.mock('#lib/bff/tasks.ts', () => ({
	listTasks: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('token-123')
}));

import { listTasks } from '#lib/bff/tasks.ts';

describe('tasks page server load', () => {
	it('returns ready state with tasks when listTasks succeeds', async () => {
		const mockedListTasks = vi.mocked(listTasks);
		mockedListTasks.mockResolvedValue({
			items: [
				{
					task_id: 'task-1',
					status: 'succeeded',
					operation: 'create',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					actor: 'admin',
					started_unix_ms: 1700000000000,
					finished_unix_ms: 1700000001000
				}
			],
			page: { page: 1, page_size: 50, total_items: 1 },
			filters: { applied: {} }
		});

		const result = (await load({
			url: new URL('http://localhost/tasks')
		} as Parameters<typeof load>[0])) as any;

		expect(result.tasks.state).toBe('ready');
		expect(result.tasks.items).toHaveLength(1);
		expect(result.tasks.page.totalItems).toBe(1);
	});

	it('returns error state when listTasks throws', async () => {
		const mockedListTasks = vi.mocked(listTasks);
		mockedListTasks.mockRejectedValue(new Error('BFF down'));

		const result = (await load({
			url: new URL('http://localhost/tasks')
		} as Parameters<typeof load>[0])) as any;

		expect(result.tasks.state).toBe('error');
		expect(result.tasks.items).toHaveLength(0);
	});

	it('passes full-dataset filters, paging and default sort to listTasks', async () => {
		const mockedListTasks = vi.mocked(listTasks);
		mockedListTasks.mockResolvedValue({
			items: [],
			page: { page: 2, page_size: 50, total_items: 120, total_pages: 3 },
			filters: { applied: {} },
			sort: { field: 'started_unix_ms', direction: 'desc' }
		});

		const result = (await load({
			url: new URL(
				'http://localhost/tasks?page=2&status=completed&resourceKind=vm&query=task&window=30d&sort=started_unix_ms&dir=desc'
			)
		} as Parameters<typeof load>[0])) as any;

		expect(mockedListTasks).toHaveBeenCalledWith(
			{
				page: 2,
				page_size: 50,
				filters: {
					status: 'succeeded',
					resource_kind: 'vm',
					query: 'task',
					window: '30d'
				},
				sort: { field: 'started_unix_ms', direction: 'desc' }
			},
			'token-123'
		);
		expect(result.tasks.filters.current).toMatchObject({
			status: 'succeeded',
			resourceKind: 'vm',
			query: 'task',
			window: '30d'
		});
		expect(result.tasks.page).toEqual({
			page: 2,
			pageSize: 50,
			totalItems: 120,
			totalPages: 3
		});
		expect(result.tasks.sort).toEqual({ field: 'started_unix_ms', direction: 'desc' });
	});

	it('treats explicit all-time as selected state while omitting the backend window filter', async () => {
		const mockedListTasks = vi.mocked(listTasks);
		mockedListTasks.mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		});

		const result = (await load({
			url: new URL('http://localhost/tasks?window=all')
		} as Parameters<typeof load>[0])) as any;

		expect(mockedListTasks).toHaveBeenCalledWith(
			expect.objectContaining({ filters: {} }),
			'token-123'
		);
		expect(result.tasks.filters.current.window).toBe('all');
	});

	it('exposes only allowlisted task filter options instead of deriving them from the page', async () => {
		const mockedListTasks = vi.mocked(listTasks);
		mockedListTasks.mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		});
		const result = (await load({
			url: new URL('http://localhost/tasks')
		} as Parameters<typeof load>[0])) as any;

		expect(result.tasks.filters.options.resourceKinds).toEqual([
			'vm',
			'node',
			'volume',
			'network'
		]);
		expect(result.tasks.filters.options.statuses).toEqual(
			expect.arrayContaining(['pending', 'rejected', 'conflict', 'awaiting-operator-input'])
		);
		expect(result.tasks.filters.options.windows).toEqual([
			'active',
			'24h',
			'7d',
			'30d',
			'all'
		]);
	});

	it('recovers from a page past the end and keeps malformed pages safe', async () => {
		const mockedListTasks = vi.mocked(listTasks);
		mockedListTasks
			.mockResolvedValueOnce({
				items: [],
				page: { page: 3, page_size: 50, total_items: 100, total_pages: 2 },
				filters: { applied: { window: '7d' } }
			})
			.mockResolvedValueOnce({
				items: [
					{
						task_id: 'task-100',
						status: 'Succeeded',
						operation: 'create',
						resource_kind: 'vm',
						resource_id: 'vm-100',
						actor: 'admin',
						started_unix_ms: 1700000000000
					}
				],
				page: { page: 2, page_size: 50, total_items: 100, total_pages: 2 },
				filters: { applied: { window: '7d' } }
			});

		const outOfRange = (await load({
			url: new URL('http://localhost/tasks?page=3')
		} as Parameters<typeof load>[0])) as any;
		expect(mockedListTasks).toHaveBeenCalledTimes(2);
		expect(mockedListTasks.mock.calls.map((call) => call[0].page)).toEqual([3, 2]);
		expect(outOfRange.tasks.page).toEqual({
			page: 2,
			pageSize: 50,
			totalItems: 100,
			totalPages: 2
		});

		mockedListTasks.mockReset();
		mockedListTasks.mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		});
		const malformed = (await load({
			url: new URL('http://localhost/tasks?page=oops&status=nonsense&resourceKind=foo&window=forever')
		} as Parameters<typeof load>[0])) as any;
		expect(mockedListTasks).toHaveBeenCalledWith(
			expect.objectContaining({
				page: 1,
				filters: { window: '7d' }
			}),
			'token-123'
		);
		expect(malformed.tasks.page).toEqual({
			page: 1,
			pageSize: 50,
			totalItems: 0,
			totalPages: 1
		});
	});
});
