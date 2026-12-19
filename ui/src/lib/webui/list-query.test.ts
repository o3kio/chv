import { describe, expect, it } from 'vitest';
import {
	canonicalPageHref,
	clearFiltersHref,
	DEFAULT_PAGE_SIZE,
	emptyPageMeta,
	filterChangeHref,
	normalizeAllowedToken,
	normalizePageMeta,
	normalizeResponseSort,
	pageChangeHref,
	pageSummaryLabel,
	parseListSort,
	parsePageParam,
	parsePageSizeParam,
	resultRangeLabel,
	sortChangeHref
} from './list-query';

const SORTS = {
	vm_id: 'asc',
	name: 'asc',
	cpu: 'asc',
	started_unix_ms: 'desc'
} as const;

describe('list query helpers', () => {
	it('normalizes malformed page and page-size parameters', () => {
		expect(parsePageParam(null)).toBe(1);
		expect(parsePageParam('')).toBe(1);
		expect(parsePageParam('abc')).toBe(1);
		expect(parsePageParam('0')).toBe(1);
		expect(parsePageParam('-4')).toBe(1);
		expect(parsePageParam('2.5')).toBe(1);
		expect(parsePageParam('999999999999999999999')).toBe(1);
		expect(parsePageParam('3')).toBe(3);
		expect(parsePageSizeParam(null)).toBe(DEFAULT_PAGE_SIZE);
		expect(parsePageSizeParam('nope')).toBe(DEFAULT_PAGE_SIZE);
		expect(parsePageSizeParam('0')).toBe(DEFAULT_PAGE_SIZE);
		expect(parsePageSizeParam('200')).toBe(200);
		expect(parsePageSizeParam('999')).toBe(200);
	});

	it('normalizes page metadata without NaN or underflow', () => {
		expect(
			normalizePageMeta({ page: 3, page_size: 50, total_items: 120 }, 3, 50)
		).toEqual({ page: 3, pageSize: 50, totalItems: 120, totalPages: 3 });
		expect(
			normalizePageMeta({ page: 9, page_size: 50, total_items: 120 }, 9, 50)
		).toEqual({ page: 3, pageSize: 50, totalItems: 120, totalPages: 3 });
		expect(
			normalizePageMeta({ page: 4, page_size: 50, total_items: 0 }, 4, 50)
		).toEqual({ page: 1, pageSize: 50, totalItems: 0, totalPages: 1 });
		expect(normalizePageMeta(undefined, 2, 50)).toEqual({
			page: 1,
			pageSize: 50,
			totalItems: 0,
			totalPages: 1
		});
		expect(emptyPageMeta(5, 50)).toMatchObject({ page: 1, totalItems: 0, totalPages: 1 });
	});

	it('formats result ranges and page summaries over the same dataset', () => {
		expect(
			resultRangeLabel({ page: 2, pageSize: 50, totalItems: 120, totalPages: 3 })
		).toBe('Showing 51–100 of 120');
		expect(
			pageSummaryLabel({ page: 2, pageSize: 50, totalItems: 120, totalPages: 3 })
		).toBe('Page 2 of 3');
		expect(
			resultRangeLabel({ page: 1, pageSize: 50, totalItems: 0, totalPages: 1 })
		).toBe('0 results');
		expect(
			resultRangeLabel({ page: 99, pageSize: 50, totalItems: 1, totalPages: 1 })
		).toBe('Showing 1–1 of 1');
	});

	it('parses allowlisted sorts and falls back on invalid values', () => {
		const fallback = { field: 'vm_id', direction: 'asc' as const };
		expect(parseListSort(new URLSearchParams('sort=cpu&dir=desc'), SORTS, fallback)).toEqual({
			field: 'cpu',
			direction: 'desc'
		});
		expect(parseListSort(new URLSearchParams('sort=cpu:descending'), SORTS, fallback)).toEqual({
			field: 'cpu',
			direction: 'desc'
		});
		expect(parseListSort(new URLSearchParams('sort=name&dir=sideways'), SORTS, fallback)).toEqual({
			field: 'name',
			direction: 'asc'
		});
		expect(parseListSort(new URLSearchParams('sort=unknown&dir=desc'), SORTS, fallback)).toEqual(
			fallback
		);
		const taskFallback = { field: 'started_unix_ms', direction: 'desc' as const };
		expect(parseListSort(new URLSearchParams('sort=started_unix_ms'), SORTS, taskFallback)).toEqual(
			{ field: 'started_unix_ms', direction: 'desc' }
		);
		expect(
			normalizeResponseSort({ field: 'name', direction: 'descending' } as never, SORTS, fallback)
		).toEqual({ field: 'name', direction: 'desc' });
		expect(normalizeResponseSort({ field: 'bogus', direction: 'asc' }, SORTS, fallback)).toEqual(
			fallback
		);
	});

	it('builds URL state that resets paging on filter and sort changes', () => {
		const current = new URL('http://localhost/vms?page=3&query=web&sort=cpu&dir=desc');
		expect(filterChangeHref(current, 'powerState', 'running')).toBe(
			'/vms?query=web&sort=cpu&dir=desc&powerState=running'
		);
		expect(filterChangeHref(current, 'query', '')).toBe('/vms?sort=cpu&dir=desc');
		expect(filterChangeHref(current, 'window', 'all', { preserveAll: true })).toBe(
			'/vms?query=web&sort=cpu&dir=desc&window=all'
		);
		expect(clearFiltersHref(current, ['query'])).toBe('/vms?sort=cpu&dir=desc');
		expect(
			clearFiltersHref(new URL('http://localhost/tasks?page=2&status=failed&window=7d&sort=actor&dir=asc'), ['status', 'window'], {
				window: 'all'
			})
		).toBe('/tasks?sort=actor&dir=asc&window=all');
		expect(sortChangeHref(current, { field: 'name', direction: 'asc' })).toBe(
			'/vms?query=web&sort=name&dir=asc'
		);
		expect(pageChangeHref(current, 2)).toBe('/vms?page=2&query=web&sort=cpu&dir=desc');
		expect(pageChangeHref(current, 1)).toBe('/vms?query=web&sort=cpu&dir=desc');
		expect(pageChangeHref(current, Number.NaN)).toBe('/vms?query=web&sort=cpu&dir=desc');
	});

	it('clears canonical and alias filter keys together and canonicalizes recovered pages', () => {
		const vmAlias = new URL('http://localhost/vms?power_state=running&node_id=node-1&page=2&sort=cpu&dir=desc');
		expect(filterChangeHref(vmAlias, 'powerState', '', { aliases: ['power_state'] })).toBe(
			'/vms?node_id=node-1&sort=cpu&dir=desc'
		);
		expect(
			filterChangeHref(vmAlias, 'powerState', 'stopped', { aliases: ['power_state'] })
		).toBe('/vms?node_id=node-1&sort=cpu&dir=desc&powerState=stopped');
		expect(
			clearFiltersHref(vmAlias, ['query', 'powerState', 'power_state', 'health', 'nodeId', 'node_id'])
		).toBe('/vms?sort=cpu&dir=desc');

		const taskAlias = new URL('http://localhost/tasks?resource_kind=vm&status=failed&page=2&sort=actor&dir=asc');
		expect(filterChangeHref(taskAlias, 'resourceKind', '', { aliases: ['resource_kind'] })).toBe(
			'/tasks?status=failed&sort=actor&dir=asc'
		);
		expect(clearFiltersHref(taskAlias, ['status', 'resourceKind', 'resource_kind', 'window'])).toBe(
			'/tasks?sort=actor&dir=asc'
		);

		const recovered = new URL('http://localhost/vms?query=web&sort=cpu&dir=desc&page=9');
		expect(canonicalPageHref(recovered, 2)).toBe('/vms?query=web&sort=cpu&dir=desc&page=2');
		expect(canonicalPageHref(new URL('http://localhost/vms?query=web&page=2'), 2)).toBeNull();
		expect(canonicalPageHref(new URL('http://localhost/vms?query=web&page=1'), 1)).toBe(
			'/vms?query=web'
		);
		expect(canonicalPageHref(new URL('http://localhost/vms?query=web&page=NaN'), 1)).toBe(
			'/vms?query=web'
		);
	});

	it('normalizes allowlisted tokens case-insensitively and ignores all/empty', () => {
		expect(normalizeAllowedToken(' Running ', ['running', 'stopped'])).toBe('running');
		expect(normalizeAllowedToken('all', ['running'])).toBeUndefined();
		expect(normalizeAllowedToken('', ['running'])).toBeUndefined();
		expect(normalizeAllowedToken('bogus', ['running'])).toBeUndefined();
	});
});
