import { listTasks } from '#lib/bff/tasks.ts';
import type { ListSort, ListTasksRequest, ListTasksResponse, TaskListItem } from '#lib/bff/types.ts';
import {
	emptyPageMeta,
	normalizeLowerToken,
	normalizePageMeta,
	normalizeResponseSort,
	parseListSort,
	parsePageParam,
	parsePageSizeParam,
	type ListPageMeta,
	type SortAllowlist
} from '#lib/webui/list-query.ts';

export const TASK_STATUS_FILTER_VALUES = [
	'queued',
	'pending',
	'accepted',
	'running',
	'retry-pending',
	'succeeded',
	'failed',
	'rejected',
	'cancelled',
	'superseded',
	'conflict',
	'awaiting-operator-input'
] as const;

export const TASK_RESOURCE_KINDS = ['vm', 'node', 'volume', 'network'] as const;
export const TASK_WINDOWS = ['active', '24h', '7d', '30d', 'all'] as const;
export const TASK_FILTER_KEYS = [
	'query',
	'status',
	'resourceKind',
	'resource_kind',
	'window'
] as const;
export const TASK_FILTER_ALIASES: Record<string, readonly string[]> = {
	resourceKind: ['resource_kind']
};

export const TASK_DEFAULT_SORT: ListSort = { field: 'started_unix_ms', direction: 'desc' };

export const TASK_SORT_ALLOWLIST: SortAllowlist = {
	task_id: 'asc',
	operation: 'asc',
	status: 'asc',
	resource_kind: 'asc',
	resource_id: 'asc',
	actor: 'asc',
	started_unix_ms: 'desc',
	finished_unix_ms: 'asc',
	duration: 'asc'
};

const TASK_STATUS_ALIASES: Record<string, string> = {
	queued: 'queued',
	pending: 'pending',
	accepted: 'accepted',
	running: 'running',
	'retry-pending': 'retry-pending',
	retry_pending: 'retry-pending',
	retrypending: 'retry-pending',
	succeeded: 'succeeded',
	success: 'succeeded',
	completed: 'succeeded',
	failed: 'failed',
	error: 'failed',
	rejected: 'rejected',
	cancelled: 'cancelled',
	canceled: 'cancelled',
	superseded: 'superseded',
	stale: 'superseded',
	conflict: 'conflict',
	'awaiting-operator-input': 'awaiting-operator-input',
	awaiting_operator_input: 'awaiting-operator-input',
	awaitingoperatorinput: 'awaiting-operator-input'
};

export type TasksListModel = {
	items: TaskListItem[];
	state: 'ready' | 'empty' | 'error';
	filters: {
		current: Record<string, string>;
		applied: Record<string, string>;
		options: {
			statuses: string[];
			resourceKinds: string[];
			windows: string[];
		};
	};
	page: ListPageMeta;
	sort: ListSort;
};

export interface TasksLoadDeps {
	searchParams: URLSearchParams;
	token: string | undefined;
}

function mapAppliedFilters(applied: Record<string, string>): Record<string, string> {
	const mapped: Record<string, string> = {};
	for (const [key, value] of Object.entries(applied)) {
		if (key === 'resource_kind') mapped.resourceKind = value;
		else mapped[key] = value;
	}
	return mapped;
}

export async function buildTasksLoad({ searchParams, token }: TasksLoadDeps): Promise<TasksListModel> {
	const requestedPage = parsePageParam(searchParams.get('page'));
	const pageSize = parsePageSizeParam(searchParams.get('page_size') ?? searchParams.get('pageSize'));
	const sort = parseListSort(searchParams, TASK_SORT_ALLOWLIST, TASK_DEFAULT_SORT);

	const filters: Record<string, string> = {};
	const current: Record<string, string> = {};

	const status = normalizeLowerToken(
		searchParams.get('status'),
		TASK_STATUS_FILTER_VALUES,
		TASK_STATUS_ALIASES
	);
	if (status) {
		filters.status = status;
		current.status = status;
	}

	const resourceKind = normalizeLowerToken(
		searchParams.get('resourceKind') ?? searchParams.get('resource_kind'),
		TASK_RESOURCE_KINDS
	);
	if (resourceKind) {
		filters.resource_kind = resourceKind;
		current.resourceKind = resourceKind;
	}

	const query = (searchParams.get('query') ?? '').trim();
	if (query) {
		filters.query = query;
		current.query = query;
	}

	const rawWindow = (searchParams.get('window') ?? '').trim().toLowerCase();
	const windowValue = TASK_WINDOWS.includes(rawWindow as (typeof TASK_WINDOWS)[number])
		? rawWindow
		: '7d';
	current.window = windowValue;
	if (windowValue !== 'all') filters.window = windowValue;

	const options = {
		statuses: [...TASK_STATUS_FILTER_VALUES],
		resourceKinds: [...TASK_RESOURCE_KINDS],
		windows: [...TASK_WINDOWS]
	};

	async function fetchPage(page: number): Promise<ListTasksResponse> {
		const request: ListTasksRequest = {
			page,
			page_size: pageSize,
			filters,
			sort
		};
		return listTasks(request, token);
	}

	try {
		let res = await fetchPage(requestedPage);
		let meta = normalizePageMeta(res.page, requestedPage, pageSize);
		if (res.items.length === 0 && meta.totalItems > 0 && requestedPage > meta.totalPages) {
			const lastPage = meta.totalPages;
			res = await fetchPage(lastPage);
			meta = normalizePageMeta(res.page, lastPage, pageSize);
		}

		return {
			items: res.items,
			state: res.items.length === 0 ? 'empty' : 'ready',
			filters: {
				current,
				applied: mapAppliedFilters(res.filters?.applied ?? {}),
				options
			},
			page: meta,
			sort: normalizeResponseSort(res.sort, TASK_SORT_ALLOWLIST, sort)
		};
	} catch (err) {
		// eslint-disable-next-line no-console
		console.error('BFF listTasks error:', err);
		return {
			items: [],
			state: 'error',
			filters: {
				current,
				applied: {},
				options
			},
			page: emptyPageMeta(requestedPage, pageSize),
			sort
		};
	}
}
