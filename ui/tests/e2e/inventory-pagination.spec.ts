import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { loginAsAdmin, mockApiResponse, waitForHydration } from './helpers';

type SortDirection = 'asc' | 'desc';
type SortSpec = { field: string; direction: SortDirection };
type ListRequest = {
	page?: number;
	page_size?: number;
	filters?: Record<string, string>;
	sort?: SortSpec;
};

type VmRecord = {
	vm_id: string;
	name: string;
	node_id: string;
	power_state: string;
	desired_power_state: string;
	observed_power_state: string;
	power_state_source: 'observed';
	health: string;
	cpu: string;
	memory: string;
	volume_count: number;
	nic_count: number;
	last_task: string;
	alerts: number;
};

type NodeRecord = {
	node_id: string;
	name: string;
	cluster: string;
	state: string;
	health: string;
	cpu: string;
	memory: string;
	storage: string;
	network: string;
	version: string;
	maintenance: boolean;
	active_tasks: number;
	alerts: number;
	hypervisor_capabilities: string[];
	schedulable: boolean;
};

type TaskRecord = {
	task_id: string;
	status: string;
	operation: string;
	resource_kind: string;
	resource_id: string;
	resource_name: string;
	actor: string;
	started_unix_ms: number;
	finished_unix_ms?: number;
};

type InventoryKind = 'vms' | 'nodes' | 'tasks';

type InventoryFixture = {
	state: {
		vms: VmRecord[];
		nodes: NodeRecord[];
		tasks: TaskRecord[];
		failVms: boolean;
		failNodes: boolean;
		failTasks: boolean;
		beforeListResponse?: (
			kind: InventoryKind,
			request: ListRequest
		) => Promise<void> | void;
		onListResponse?: (kind: InventoryKind, request: ListRequest) => void;
	};
	requests: {
		vms: ListRequest[];
		nodes: ListRequest[];
		tasks: ListRequest[];
	};
};

const pad3 = (value: number) => String(value).padStart(3, '0');

function makeVms(count = 120): VmRecord[] {
	return Array.from({ length: count }, (_, index) => {
		const n = index + 1;
		const id = `vm-${pad3(n)}`;
		const isWeb = n <= 105;
		const powerState = isWeb ? 'running' : 'stopped';
		const cpu = n === 1 ? '9' : n === 2 ? '100' : n === 3 ? '20' : String(30 + (n % 10));
		return {
			vm_id: id,
			name: isWeb ? `web-${pad3(n)}` : `db-${pad3(n)}`,
			node_id: n % 4 === 0 ? 'node-2' : 'node-1',
			power_state: powerState,
			desired_power_state: powerState,
			observed_power_state: powerState,
			power_state_source: 'observed',
			health: isWeb ? 'healthy' : n % 5 === 0 ? 'warning' : 'healthy',
			cpu,
			memory: `${n * 2} GB`,
			volume_count: n % 3,
			nic_count: 1,
			last_task: n % 2 === 0 ? 'stopped' : 'created',
			alerts: 0
		};
	});
}

function makeNodes(count = 120): NodeRecord[] {
	return Array.from({ length: count }, (_, index) => {
		const n = index + 1;
		const cpu = n === 1 ? '9' : n === 2 ? '100' : n === 3 ? '20' : String(30 + (n % 10));
		return {
			node_id: `node-${pad3(n)}`,
			name: `hv-${pad3(n)}`,
			cluster: n % 2 === 0 ? 'cloud-b' : 'cloud-a',
			state: n % 10 === 0 ? 'Degraded' : 'TenantReady',
			health: n % 10 === 0 ? 'warning' : 'healthy',
			cpu,
			memory: `${64 + (n % 8) * 16} GB`,
			storage: `${1 + (n % 4)} TB`,
			network: '10 Gbps',
			version: 'v1.0.0',
			maintenance: n % 5 === 0,
			active_tasks: n % 4,
			alerts: n % 10 === 0 ? 1 : 0,
			hypervisor_capabilities: ['kvm'],
			schedulable: n % 5 !== 0
		};
	});
}

const TASK_OPERATIONS = ['CreateVm', 'StartVm', 'StopVm', 'DeleteVm', 'MigrateVm'];
const TASK_STATUSES = ['Succeeded', 'Failed', 'Running', 'Pending', 'Accepted'];
const TASK_RESOURCE_KINDS = ['vm', 'node', 'volume'];

function makeTasks(count = 120): TaskRecord[] {
	const base = Date.now() - 60_000;
	return Array.from({ length: count }, (_, index) => {
		const n = index + 1;
		const status = n % 5 === 0 ? 'Rejected' : TASK_STATUSES[(n - 1) % TASK_STATUSES.length];
		const resourceKind = TASK_RESOURCE_KINDS[(n - 1) % TASK_RESOURCE_KINDS.length];
		const started = base - (n - 1) * 60_000;
		const finished = status === 'Succeeded' || status === 'Failed' || status === 'Rejected'
			? started + 5_000
			: undefined;
		return {
			task_id: `task-${pad3(n)}`,
			status,
			operation: TASK_OPERATIONS[(n - 1) % TASK_OPERATIONS.length],
			resource_kind: resourceKind,
			resource_id: `${resourceKind}-${pad3(n)}`,
			resource_name: `${resourceKind}-${pad3(n)}`,
			actor: n % 2 === 0 ? 'operator' : 'admin',
			started_unix_ms: started,
			...(finished === undefined ? {} : { finished_unix_ms: finished })
		};
	});
}

function createFixture(): InventoryFixture {
	return {
		state: {
			vms: makeVms(),
			nodes: makeNodes(),
			tasks: makeTasks(),
			failVms: false,
			failNodes: false,
			failTasks: false
		},
		requests: { vms: [], nodes: [], tasks: [] }
	};
}

function resolveSort(
	raw: SortSpec | undefined,
	allowed: Record<string, SortDirection>,
	fallback: SortSpec
): SortSpec {
	if (!raw || typeof raw.field !== 'string') return { ...fallback };
	const field = raw.field.trim().toLowerCase();
	const matched = Object.keys(allowed).find((candidate) => candidate.toLowerCase() === field);
	const direction = raw.direction === 'asc' || raw.direction === 'desc' ? raw.direction : null;
	if (!matched || !direction) return { ...fallback };
	return { field: matched, direction };
}

function sortRecords<T>(
	records: T[],
	sort: SortSpec,
	valueOf: (record: T, field: string) => string | number | null | undefined,
	tieBreak: (a: T, b: T) => number
): T[] {
	const factor = sort.direction === 'asc' ? 1 : -1;
	return [...records].sort((a, b) => {
		const left = valueOf(a, sort.field);
		const right = valueOf(b, sort.field);
		if (left === right) return tieBreak(a, b);
		if (left === null || left === undefined) return 1;
		if (right === null || right === undefined) return -1;
		if (typeof left === 'number' && typeof right === 'number') {
			return left === right ? tieBreak(a, b) : (left - right) * factor;
		}
		const comparison = String(left).localeCompare(String(right), undefined, { numeric: true });
		return comparison === 0 ? tieBreak(a, b) : comparison * factor;
	});
}

function paginate<T>(records: T[], request: ListRequest) {
	const pageSize = Math.max(1, Math.min(200, Math.trunc(Number(request.page_size) || 50)));
	const requestedPage = Math.max(1, Math.trunc(Number(request.page) || 1));
	const totalItems = records.length;
	const totalPages = Math.ceil(totalItems / pageSize);
	const start = (requestedPage - 1) * pageSize;
	return {
		items: records.slice(start, start + pageSize),
		page: {
			page: requestedPage,
			page_size: pageSize,
			total_items: totalItems,
			total_pages: totalPages
		}
	};
}

function readRequest(route: { request: () => { postDataJSON: () => unknown } }): ListRequest {
	return (route.request().postDataJSON() ?? {}) as ListRequest;
}

async function installInventoryFixture(page: Page, fixture: InventoryFixture) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', {
		clusters_total: 1,
		clusters_healthy: 1,
		clusters_degraded: 0,
		nodes_total: 120,
		nodes_degraded: 0,
		vms_running: 105,
		vms_desired_running: 105,
		vms_observed_running: 105,
		vms_observed_known: 120,
		vms_observed_unknown: 0,
		vms_total: 120,
		active_tasks: 0,
		unresolved_alerts: 0,
		maintenance_nodes: 24,
		capacity_hotspots: 0,
		alerts: [],
		recent_tasks: []
	});
	await mockApiResponse(page, '**/v1/images', {
		items: [],
		page: { page: 1, page_size: 50, total_items: 0 },
		filters: { applied: {} }
	});
	await mockApiResponse(page, '**/v1/networks', {
		items: [],
		page: { page: 1, page_size: 50, total_items: 0 },
		filters: { applied: {} }
	});
	await mockApiResponse(page, '**/v1/volumes', {
		items: [],
		page: { page: 1, page_size: 50, total_items: 0 },
		filters: { applied: {} }
	});
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});

	await page.route(/\/v1\/vms$/, async (route) => {
		const body = readRequest(route);
		fixture.requests.vms.push(body);
		if (fixture.state.failVms) {
			await route.fulfill({
				status: 500,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'vm inventory unavailable', code: 'INTERNAL' })
			});
			return;
		}
		await fixture.state.beforeListResponse?.('vms', body);
		const filters = body.filters ?? {};
		const applied: Record<string, string> = {};
		let records = [...fixture.state.vms];
		const query = filters.query?.trim();
		if (query) {
			const needle = query.toLowerCase();
			records = records.filter((record) =>
				[record.vm_id, record.name, record.node_id].some((value) =>
					value.toLowerCase().includes(needle)
				)
			);
			applied.query = query;
		}
		const powerState = filters.powerState?.trim().toLowerCase();
		if (powerState) {
			const wanted = powerState === 'crashed' ? 'failed' : powerState;
			records = records.filter((record) => record.power_state.toLowerCase() === wanted);
			applied.powerState = powerState;
		}
		const health = filters.health?.trim().toLowerCase();
		if (health) {
			records = records.filter((record) => record.health.toLowerCase() === health);
			applied.health = health;
		}
		const nodeId = filters.nodeId?.trim().toLowerCase();
		if (nodeId) {
			records = records.filter((record) => record.node_id.toLowerCase() === nodeId);
			applied.nodeId = filters.nodeId!.trim();
		}
		const allowed: Record<string, SortDirection> = {
			vm_id: 'asc',
			name: 'asc',
			node_id: 'asc',
			power_state: 'asc',
			health: 'asc',
			cpu: 'asc',
			memory: 'asc',
			volume_count: 'asc',
			nic_count: 'asc',
			last_task: 'asc'
		};
		const sort = resolveSort(body.sort, allowed, { field: 'vm_id', direction: 'asc' });
		const values: Record<string, (record: VmRecord) => string | number> = {
			vm_id: (record) => record.vm_id,
			name: (record) => record.name,
			node_id: (record) => record.node_id,
			power_state: (record) => record.power_state.toLowerCase(),
			health: (record) => record.health.toLowerCase(),
			cpu: (record) => Number(record.cpu),
			memory: (record) => Number.parseFloat(record.memory),
			volume_count: (record) => record.volume_count,
			nic_count: (record) => record.nic_count,
			last_task: (record) => record.last_task.toLowerCase()
		};
		records = sortRecords(
			records,
			sort,
			(record, field) => values[field]?.(record),
			(a, b) => a.vm_id.localeCompare(b.vm_id)
		);
		const result = paginate(records, body);
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({ ...result, filters: { applied }, sort })
		});
		fixture.state.onListResponse?.('vms', body);
	});

	await page.route(/\/v1\/nodes$/, async (route) => {
		const body = readRequest(route);
		fixture.requests.nodes.push(body);
		if (fixture.state.failNodes) {
			await route.fulfill({
				status: 500,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'node inventory unavailable', code: 'INTERNAL' })
			});
			return;
		}
		await fixture.state.beforeListResponse?.('nodes', body);
		const filters = body.filters ?? {};
		const applied: Record<string, string> = {};
		let records = [...fixture.state.nodes];
		const query = filters.query?.trim();
		if (query) {
			const needle = query.toLowerCase();
			records = records.filter((record) =>
				[record.node_id, record.name, record.cluster].some((value) =>
					value.toLowerCase().includes(needle)
				)
			);
			applied.query = query;
		}
		const state = filters.state?.trim();
		if (state) {
			const wanted = state.toLowerCase();
			records = records.filter((record) => {
				const actual = record.state.toLowerCase();
				if (wanted === 'online' || wanted === 'ready') {
					return actual.endsWith('ready') || actual === 'online';
				}
				if (wanted === 'offline') return actual === 'unreachable';
				if (wanted === 'error') return actual === 'failed';
				return actual === wanted;
			});
			applied.state = state;
		}
		const maintenance = filters.maintenance?.trim().toLowerCase();
		if (maintenance === 'true' || maintenance === 'false') {
			const wanted = maintenance === 'true';
			records = records.filter((record) => record.maintenance === wanted);
			applied.maintenance = maintenance;
		}
		const allowed: Record<string, SortDirection> = {
			node_id: 'asc',
			name: 'asc',
			cluster: 'asc',
			state: 'asc',
			health: 'asc',
			cpu: 'asc',
			memory: 'asc',
			storage: 'asc',
			version: 'asc',
			maintenance: 'asc',
			active_tasks: 'asc',
			alerts: 'asc',
			hypervisor_capabilities: 'asc'
		};
		const sort = resolveSort(body.sort, allowed, { field: 'node_id', direction: 'asc' });
		const values: Record<string, (record: NodeRecord) => string | number> = {
			node_id: (record) => record.node_id,
			name: (record) => record.name,
			cluster: (record) => record.cluster,
			state: (record) => record.state.toLowerCase(),
			health: (record) => record.health.toLowerCase(),
			cpu: (record) => Number(record.cpu),
			memory: (record) => Number.parseFloat(record.memory),
			storage: (record) => Number.parseFloat(record.storage),
			version: (record) => record.version,
			maintenance: (record) => (record.maintenance ? 1 : 0),
			active_tasks: (record) => record.active_tasks,
			alerts: (record) => record.alerts,
			hypervisor_capabilities: (record) => record.hypervisor_capabilities.join(',')
		};
		records = sortRecords(
			records,
			sort,
			(record, field) => values[field]?.(record),
			(a, b) => a.node_id.localeCompare(b.node_id)
		);
		const result = paginate(records, body);
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({ ...result, filters: { applied }, sort })
		});
		fixture.state.onListResponse?.('nodes', body);
	});

	await page.route(/\/v1\/tasks$/, async (route) => {
		const body = readRequest(route);
		fixture.requests.tasks.push(body);
		if (fixture.state.failTasks) {
			await route.fulfill({
				status: 500,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'task inventory unavailable', code: 'INTERNAL' })
			});
			return;
		}
		await fixture.state.beforeListResponse?.('tasks', body);
		const filters = body.filters ?? {};
		const applied: Record<string, string> = {};
		let records = [...fixture.state.tasks];
		const query = filters.query?.trim();
		if (query) {
			const needle = query.toLowerCase();
			records = records.filter((record) =>
				[record.task_id, record.operation, record.resource_id, record.actor].some((value) =>
					value.toLowerCase().includes(needle)
				)
			);
			applied.query = query;
		}
		const status = filters.status?.trim().toLowerCase();
		if (status) {
			const statusNames: Record<string, string[]> = {
				queued: ['pending', 'accepted'],
				pending: ['pending'],
				accepted: ['accepted'],
				running: ['running'],
				'retry-pending': ['retrypending'],
				succeeded: ['succeeded'],
				failed: ['failed'],
				rejected: ['rejected'],
				cancelled: ['cancelled'],
				superseded: ['stale'],
				conflict: ['conflict'],
				'awaiting-operator-input': ['awaitingoperatorinput']
			};
			const wanted = statusNames[status] ?? [status];
			records = records.filter((record) => wanted.includes(record.status.toLowerCase()));
			applied.status = status;
		}
		const resourceKind = (filters.resource_kind ?? filters.resourceKind)?.trim().toLowerCase();
		if (resourceKind) {
			records = records.filter((record) => record.resource_kind.toLowerCase() === resourceKind);
			applied.resource_kind = resourceKind;
		}
		const windowValue = filters.window?.trim().toLowerCase();
		if (windowValue) {
			const now = Date.now();
			if (windowValue === 'active') {
				const active = new Set(['pending', 'accepted', 'running', 'retrypending', 'awaitingoperatorinput']);
				records = records.filter((record) => active.has(record.status.toLowerCase()));
			} else if (windowValue === '24h' || windowValue === '7d' || windowValue === '30d') {
				const durationMs = windowValue === '24h' ? 86_400_000 : windowValue === '7d' ? 604_800_000 : 2_592_000_000;
				records = records.filter((record) => record.started_unix_ms >= now - durationMs);
			}
			applied.window = windowValue;
		}
		const allowed: Record<string, SortDirection> = {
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
		const sort = resolveSort(body.sort, allowed, { field: 'started_unix_ms', direction: 'desc' });
		const values: Record<string, (record: TaskRecord) => string | number | null | undefined> = {
			task_id: (record) => record.task_id,
			operation: (record) => record.operation.toLowerCase(),
			status: (record) => record.status.toLowerCase(),
			resource_kind: (record) => record.resource_kind.toLowerCase(),
			resource_id: (record) => record.resource_id.toLowerCase(),
			actor: (record) => record.actor.toLowerCase(),
			started_unix_ms: (record) => record.started_unix_ms,
			finished_unix_ms: (record) => record.finished_unix_ms,
			duration: (record) =>
				record.finished_unix_ms === undefined
					? undefined
					: record.finished_unix_ms - record.started_unix_ms
		};
		records = sortRecords(
			records,
			sort,
			(record, field) => values[field]?.(record),
			(a, b) => a.task_id.localeCompare(b.task_id)
		);
		const result = paginate(records, body);
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({ ...result, filters: { applied }, sort })
		});
		fixture.state.onListResponse?.('tasks', body);
	});
}

async function expectUrlParams(
	page: Page,
	expected: Record<string, string | null>,
	timeout = 5_000
) {
	await expect
		.poll(
			() => {
				const params = new URL(page.url()).searchParams;
				return Object.fromEntries(Object.keys(expected).map((key) => [key, params.get(key)]));
			},
			{ timeout }
		)
		.toEqual(expected);
}

async function navigateClientSide(page: Page, href: string) {
	await page.evaluate((target) => {
		const anchor = document.createElement('a');
		anchor.href = target;
		document.body.appendChild(anchor);
		anchor.click();
		anchor.remove();
	}, href);
}

const SETTLE_TIMEOUT = 15_000;

async function expectCanonicalUrlParams(page: Page, expected: Record<string, string | null>) {
	await expectUrlParams(page, expected, SETTLE_TIMEOUT);
}

async function expectPagerLabel(page: Page, label: string) {
	await expect(page.getByTestId('pager-page-label')).toHaveText(label, { timeout: SETTLE_TIMEOUT });
}

function listRequests(requests: ListRequest[]): ListRequest[] {
	return requests.filter((request) => (request.page_size ?? 50) === 50);
}

async function expectAxeClean(page: Page, label: string) {
	const results = await new AxeBuilder({ page })
		.options({
			runOnly: {
				type: 'tag',
				values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']
			},
			rules: {
				'target-size': { enabled: true },
				'color-contrast': { enabled: false }
			}
		})
		.analyze();
	const violations = results.violations.map((violation) => ({
		id: violation.id,
		impact: violation.impact,
		targets: violation.nodes.map((node) => node.target.join(' '))
	}));
	expect(violations, `Axe violations for ${label}`).toEqual([]);
}

async function expectNoHorizontalOverflow(page: Page, label: string) {
	const overflow = await page.evaluate(() => ({
		document: document.documentElement.scrollWidth,
		body: document.body.scrollWidth,
		viewport: window.innerWidth
	}));
	expect(overflow.document, `${label}: document scroll width`).toBeLessThanOrEqual(
		overflow.viewport + 1
	);
	expect(overflow.body, `${label}: body scroll width`).toBeLessThanOrEqual(overflow.viewport + 1);
}

test.describe('Inventory pagination, filtering, sorting, and URL state (#1125)', () => {
	test.describe.configure({ timeout: 90_000 });

	test('instances paginate and sort numerically, keep sort sticky, and reset to page 1 on filter changes', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/vms');
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
		await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled();
		await expect(
			page.locator('.inventory-metric').filter({ hasText: 'Matching instances' })
		).toContainText('120');
		await expect(page.getByText('Observed running (page)')).toBeVisible();

		await page.getByRole('button', { name: 'Next page' }).click();
		await expectUrlParams(page, { page: '2' });
		await expect(page.getByRole('link', { name: 'web-051', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 51–100 of 120')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 3');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 2,
			page_size: 50,
			filters: {},
			sort: { field: 'vm_id', direction: 'asc' }
		});

		const vcpuHeader = page.getByRole('columnheader', { name: 'vCPUs', exact: true });
		await page.getByRole('button', { name: 'vCPUs', exact: true }).click();
		await expectUrlParams(page, { sort: 'cpu', dir: 'asc', page: null });
		await expect(vcpuHeader).toHaveAttribute('aria-sort', 'ascending');
		await expect(page.getByRole('table').locator('tbody tr').first()).toContainText('web-001');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			sort: { field: 'cpu', direction: 'asc' }
		});

		await page.getByRole('button', { name: 'vCPUs', exact: true }).click();
		await expectUrlParams(page, { sort: 'cpu', dir: 'desc', page: null });
		await expect(vcpuHeader).toHaveAttribute('aria-sort', 'descending');
		await expect(page.getByRole('table').locator('tbody tr').first()).toContainText('web-002');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			sort: { field: 'cpu', direction: 'desc' }
		});

		await page.getByRole('button', { name: 'Next page' }).click();
		await expectUrlParams(page, { page: '2', sort: 'cpu', dir: 'desc' });
		await expect(vcpuHeader).toHaveAttribute('aria-sort', 'descending');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 2,
			sort: { field: 'cpu', direction: 'desc' }
		});

		await page.getByRole('button', { name: /Filters/ }).click();
		await page.getByLabel('Power', { exact: true }).selectOption('running');
		await expectUrlParams(page, {
			page: null,
			sort: 'cpu',
			dir: 'desc',
			powerState: 'running'
		});
		await expect(page.getByText('Power: Running')).toBeVisible();
		await expect(page.getByText('Showing 1–50 of 105')).toBeVisible();
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: { powerState: 'running' },
			sort: { field: 'cpu', direction: 'desc' }
		});
	});

	test('instance filters apply before paging and survive remove, back/forward, clear, and hard reload', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		const initial =
			'/vms?query=web&powerState=running&health=healthy&page=3&sort=name&dir=asc';
		await page.goto(initial);
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-101', exact: true })).toBeVisible();
		await expect(page.getByRole('link', { name: 'web-105', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 101–105 of 105')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('web');
		await expect(page.getByText('Power: Running')).toBeVisible();
		await expect(page.getByText('Health: Healthy')).toBeVisible();
		await expect(
			page.getByRole('columnheader', { name: 'Instance', exact: true })
		).toHaveAttribute('aria-sort', 'ascending');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 3,
			filters: { query: 'web', powerState: 'running', health: 'healthy' },
			sort: { field: 'name', direction: 'asc' }
		});

		await page.reload();
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-101', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 101–105 of 105')).toBeVisible();
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('web');
		await expect(
			page.getByRole('columnheader', { name: 'Instance', exact: true })
		).toHaveAttribute('aria-sort', 'ascending');

		await page.getByRole('textbox', { name: 'Search' }).fill('');
		await expectUrlParams(page, {
			query: null,
			page: null,
			powerState: 'running',
			health: 'healthy',
			sort: 'name',
			dir: 'asc'
		});
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('');
		await expect(page.getByText('Power: Running')).toBeVisible();
		await expect(page.getByText('Showing 1–50 of 105')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: { powerState: 'running', health: 'healthy' },
			sort: { field: 'name', direction: 'asc' }
		});

		await page.goBack();
		await expectUrlParams(page, {
			query: 'web',
			page: '3',
			powerState: 'running',
			health: 'healthy'
		});
		await expect(page.getByRole('link', { name: 'web-101', exact: true })).toBeVisible();
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('web');
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');

		await page.goForward();
		await expectUrlParams(page, { query: null, page: null, powerState: 'running' });
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('');
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');

		await page.getByRole('button', { name: 'Clear all' }).click();
		await expectUrlParams(page, {
			query: null,
			powerState: null,
			health: null,
			page: null,
			sort: 'name',
			dir: 'asc'
		});
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: {},
			sort: { field: 'name', direction: 'asc' }
		});
	});

	test('instances recover from malformed URLs, empty and error states, and a deleted last row', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/vms?page=NaN&sort=password&dir=sideways&powerState=bogus');
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
		await expect(page.locator('body')).not.toContainText('NaN');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: {},
			sort: { field: 'vm_id', direction: 'asc' }
		});

		await page.goto('/vms?query=missing-instance');
		await waitForHydration(page);
		await expect(page.getByText('No instances match these filters')).toBeVisible();
		await expect(page.getByText('0 results')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 1');
		await expect(page.locator('body')).not.toContainText('NaN');
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: { query: 'missing-instance' }
		});

		fixture.state.failVms = true;
		await page.goto('/vms?page=2');
		await waitForHydration(page);
		await expect(page.getByText('Infrastructure communication failure')).toBeVisible();
		await expect(page.getByTestId('inventory-pager')).toHaveCount(0);
		await expect(page.locator('body')).not.toContainText('NaN');
		fixture.state.failVms = false;

		fixture.state.vms = makeVms(101);
		await page.goto('/vms?query=web&page=3');
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-101', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');

		// Simulate the backend losing the only row on page 3. Reloading the
		// same URL must clamp to page 2 and refetch instead of rendering
		// NaN/underflow or an empty page with a stale "Page 3 of 3".
		fixture.state.vms.pop();
		const beforeReload = listRequests(fixture.requests.vms).length;
		await page.reload();
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-051', exact: true })).toBeVisible();
		await expect(page.getByRole('link', { name: 'web-100', exact: true })).toBeVisible();
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 2');
		await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled();
		await expectUrlParams(page, { query: 'web', page: '2' });
		await expect(page.locator('body')).not.toContainText('NaN');
		expect(
			listRequests(fixture.requests.vms)
				.slice(beforeReload)
				.map((request) => request.page)
		).toEqual([3, 2]);
	});

	test('hosts sort numerically with sticky sort, page-scoped counts, and allowlisted filters', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/nodes?sort=cpu&dir=desc');
		await waitForHydration(page);
		const cpuHeader = page.getByRole('columnheader', { name: 'CPU capacity', exact: true });
		await expect(page.getByRole('table').locator('tbody tr').first()).toContainText('hv-002');
		await expect(page.getByRole('table').locator('tbody tr').first()).toContainText('100');
		await expect(cpuHeader).toHaveAttribute('aria-sort', 'descending');
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();
		expect(listRequests(fixture.requests.nodes).at(-1)).toMatchObject({
			page: 1,
			filters: {},
			sort: { field: 'cpu', direction: 'desc' }
		});

		await page.getByRole('button', { name: 'Next page' }).click();
		await expectUrlParams(page, { page: '2', sort: 'cpu', dir: 'desc' });
		await expect(page.getByText('Showing 51–100 of 120')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 3');
		await expect(cpuHeader).toHaveAttribute('aria-sort', 'descending');
		expect(listRequests(fixture.requests.nodes).at(-1)).toMatchObject({
			page: 2,
			sort: { field: 'cpu', direction: 'desc' }
		});

		await page.getByRole('button', { name: 'Next page' }).click();
		await expectUrlParams(page, { page: '3', sort: 'cpu', dir: 'desc' });
		await expect(page.getByText('Showing 101–120 of 120')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');
		await expect(cpuHeader).toHaveAttribute('aria-sort', 'descending');
		await expect(page.getByRole('button', { name: 'Next page' })).toBeDisabled();

		await page.getByRole('button', { name: 'CPU capacity', exact: true }).click();
		await expectUrlParams(page, { page: null, sort: 'cpu', dir: 'asc' });
		await expect(cpuHeader).toHaveAttribute('aria-sort', 'ascending');
		await expect(page.getByRole('table').locator('tbody tr').first()).toContainText('hv-001');
		expect(listRequests(fixture.requests.nodes).at(-1)).toMatchObject({
			page: 1,
			sort: { field: 'cpu', direction: 'asc' }
		});

		await page.getByRole('button', { name: /Filters/ }).click();
		await page.getByLabel('Maintenance', { exact: true }).selectOption('false');
		await expectUrlParams(page, { maintenance: 'false', page: null, sort: 'cpu', dir: 'asc' });
		await expect(page.getByText('Maintenance: Not in maintenance')).toBeVisible();
		await expect(page.getByText('Showing 1–50 of 96')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 2');
		await expect(
			page.locator('.inventory-metric').filter({ hasText: 'Matching hosts' })
		).toContainText('96');
		await expect(
			page.locator('.inventory-metric').filter({ hasText: 'On this page' })
		).toContainText('50');
		expect(listRequests(fixture.requests.nodes).at(-1)).toMatchObject({
			page: 1,
			filters: { maintenance: 'false' },
			sort: { field: 'cpu', direction: 'asc' }
		});

		await page.getByRole('button', { name: 'Remove Maintenance filter' }).click();
		await expectUrlParams(page, { maintenance: null, page: null });
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();

		await page.getByLabel('State', { exact: true }).selectOption('Degraded');
		await expectUrlParams(page, { state: 'Degraded', page: null });
		await expect(page.getByText('State: Degraded')).toBeVisible();
		await expect(page.getByText('Showing 1–12 of 12')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 1');
		expect(listRequests(fixture.requests.nodes).at(-1)).toMatchObject({
			page: 1,
			filters: { state: 'Degraded' }
		});
	});

	test('tasks use the full-dataset default time sort, paging, status labels, and allowlisted filters', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/tasks?page=3');
		await waitForHydration(page);
		await page.getByRole('button', { name: /Filters/ }).click();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');
		await expect(page.getByText('Showing 101–120 of 120')).toBeVisible();
		await expect(page.getByText('task-101', { exact: true })).toBeVisible();
		await expect(
			page.getByRole('columnheader', { name: 'Started', exact: true })
		).toHaveAttribute('aria-sort', 'descending');
		await expect(page.getByText('Window: Last 7 days')).toBeVisible();
		await expect(
			page.locator('.compact-metric-card').filter({ hasText: 'Matching tasks' })
		).toContainText('120');
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 3,
			filters: { window: '7d' },
			sort: { field: 'started_unix_ms', direction: 'desc' }
		});

		const statusOptions = await page.getByLabel('Status', { exact: true }).locator('option').allTextContents();
		expect(statusOptions).toEqual(
			expect.arrayContaining(['Pending', 'Accepted', 'Retry pending', 'Rejected', 'Conflict', 'Awaiting Input'])
		);

		await page.getByRole('button', { name: 'Started', exact: true }).click();
		await expectUrlParams(page, {
			page: null,
			sort: 'started_unix_ms',
			dir: 'asc'
		});
		await expect(
			page.getByRole('columnheader', { name: 'Started', exact: true })
		).toHaveAttribute('aria-sort', 'ascending');
		await expect(page.getByText('task-120', { exact: true })).toBeVisible();
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: { window: '7d' },
			sort: { field: 'started_unix_ms', direction: 'asc' }
		});

		// The generic All option maps to explicit all-time (window=all), and the
		// active chip/count remain visible instead of hiding that state.
		await page.getByLabel('Window', { exact: true }).selectOption('');
		await expectUrlParams(page, {
			page: null,
			window: 'all',
			sort: 'started_unix_ms',
			dir: 'asc'
		});
		await expect(page.getByText('Window: All time')).toBeVisible();
		await expect(page.locator('.filter-badge')).toHaveText('1');
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: {},
			sort: { field: 'started_unix_ms', direction: 'asc' }
		});

		// Removing the Window chip selects all-time instead of silently leaving 7 days.
		await page.getByLabel('Window', { exact: true }).selectOption('30d');
		await expectUrlParams(page, { window: '30d', page: null });
		await expect(page.getByText('Window: Last 30 days')).toBeVisible();
		await page.getByRole('button', { name: 'Remove Window filter' }).click();
		await expectUrlParams(page, { window: 'all', page: null });
		await expect(page.getByText('Window: All time')).toBeVisible();
		await expect(page.locator('.filter-badge')).toHaveText('1');
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: {}
		});

		await page.getByLabel('Window', { exact: true }).selectOption('7d');
		await expectUrlParams(page, { window: '7d', page: null });
		await expect(page.getByText('Window: Last 7 days')).toBeVisible();

		await page.getByLabel('Status', { exact: true }).selectOption('rejected');
		await expectUrlParams(page, {
			status: 'rejected',
			page: null,
			sort: 'started_unix_ms',
			dir: 'asc'
		});
		await expect(page.getByText('Status: Rejected')).toBeVisible();
		await expect(page.getByText('Showing 1–24 of 24')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 1');
		await expect(
			page.getByRole('table').getByText('Rejected', { exact: true }).first()
		).toBeVisible();
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: { status: 'rejected', window: '7d' },
			sort: { field: 'started_unix_ms', direction: 'asc' }
		});

		await page.getByLabel('Resource', { exact: true }).selectOption('vm');
		await expectUrlParams(page, {
			status: 'rejected',
			resourceKind: 'vm',
			page: null
		});
		await expect(page.getByText('Resource: Instance')).toBeVisible();
		await expect(page.getByText('Showing 1–8 of 8')).toBeVisible();
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: { status: 'rejected', resource_kind: 'vm', window: '7d' }
		});

		await page.getByRole('button', { name: 'Clear all' }).click();
		await expectUrlParams(page, {
			query: null,
			status: null,
			resourceKind: null,
			window: 'all',
			page: null,
			sort: 'started_unix_ms',
			dir: 'asc'
		});
		await expect(page.getByText('Status: Rejected')).toHaveCount(0);
		await expect(page.getByText('Resource: Instance')).toHaveCount(0);
		await expect(page.getByText('Window: Last 7 days')).toHaveCount(0);
		await expect(page.getByText('Window: All time')).toBeVisible();
		await expect(page.locator('.filter-badge')).toHaveText('1');
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: {},
			sort: { field: 'started_unix_ms', direction: 'asc' }
		});
	});

	test('snake_case filter aliases clear from chips and Clear all', async ({ page }) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/vms?power_state=running&node_id=node-1&page=2');
		await waitForHydration(page);
		await expect(page.getByText('Power: Running')).toBeVisible();
		await expect(page.getByText('Host: node-1')).toBeVisible();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 2');

		await page.getByRole('button', { name: 'Remove Power filter' }).click();
		await expectUrlParams(page, {
			power_state: null,
			powerState: null,
			node_id: 'node-1',
			page: null
		});
		await expect(page.getByText('Power: Running')).toHaveCount(0);
		await expect(page.getByText('Host: node-1')).toBeVisible();
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: { nodeId: 'node-1' }
		});

		await page.getByRole('button', { name: 'Clear all' }).click();
		await expectUrlParams(page, {
			power_state: null,
			node_id: null,
			nodeId: null,
			powerState: null,
			page: null
		});
		expect(listRequests(fixture.requests.vms).at(-1)).toMatchObject({
			page: 1,
			filters: {}
		});

		await page.goto('/tasks?resource_kind=vm&window=7d');
		await waitForHydration(page);
		await expect(page.getByText('Resource: Instance')).toBeVisible();
		await page.getByRole('button', { name: 'Remove Resource filter' }).click();
		await expectUrlParams(page, {
			resource_kind: null,
			resourceKind: null,
			window: '7d',
			page: null
		});
		await expect(page.getByText('Resource: Instance')).toHaveCount(0);
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: { window: '7d' }
		});

		await page.goto('/tasks?resource_kind=vm&status=failed&window=7d');
		await waitForHydration(page);
		await expect(page.getByText('Resource: Instance')).toBeVisible();
		await page.getByRole('button', { name: 'Clear all' }).click();
		await expectUrlParams(page, {
			resource_kind: null,
			resourceKind: null,
			status: null,
			window: 'all',
			page: null
		});
		expect(listRequests(fixture.requests.tasks).at(-1)).toMatchObject({
			page: 1,
			filters: {}
		});
	});

	test('out-of-range recovery canonicalizes host and task URLs while preserving query state', async ({
		page
	}) => {
		const fixture = createFixture();
		fixture.state.nodes = makeNodes(101);
		fixture.state.tasks = makeTasks(101);
		await installInventoryFixture(page, fixture);

		await page.goto('/nodes?query=hv&sort=cpu&dir=desc&page=3');
		await waitForHydration(page);
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();

		fixture.state.nodes.pop();
		const nodesBeforeReload = listRequests(fixture.requests.nodes).length;
		await page.reload();
		await waitForHydration(page);
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 2');
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();
		await expectUrlParams(page, { query: 'hv', sort: 'cpu', dir: 'desc', page: '2' });
		expect(
			listRequests(fixture.requests.nodes)
				.slice(nodesBeforeReload)
				.map((request) => request.page)
		).toEqual([3, 2]);

		await page.goto('/tasks?query=task&window=7d&sort=started_unix_ms&dir=desc&page=3');
		await waitForHydration(page);
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();

		fixture.state.tasks.pop();
		const tasksBeforeReload = listRequests(fixture.requests.tasks).length;
		await page.reload();
		await waitForHydration(page);
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 2');
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();
		await expectUrlParams(page, {
			query: 'task',
			window: '7d',
			sort: 'started_unix_ms',
			dir: 'desc',
			page: '2'
		});
		const taskRequestsAfterReload = listRequests(fixture.requests.tasks)
			.slice(tasksBeforeReload)
			.map((request) => request.page);
		expect(taskRequestsAfterReload.slice(0, 2)).toEqual([3, 2]);
		// Tasks are not cached, so the canonical non-shallow replace reloads the
		// clamped page once and must not loop back to the out-of-range page.
		expect(taskRequestsAfterReload.slice(2)).toEqual([2]);
	});

	test('live refresh canonicalizes out-of-range pages after last-row loss across inventories', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/vms?query=web&page=3');
		await waitForHydration(page);
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–105 of 105')).toBeVisible();
		fixture.state.vms = makeVms(100);
		await page.getByTestId('refresh-data').click();
		await expectUrlParams(page, { query: 'web', page: '2' }, SETTLE_TIMEOUT);
		await expectPagerLabel(page, 'Page 2 of 2');
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();

		await page.goto('/nodes?query=hv&page=3');
		await waitForHydration(page);
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–120 of 120')).toBeVisible();
		fixture.state.nodes = makeNodes(100);
		await page.getByTestId('refresh-data').click();
		await expectUrlParams(page, { query: 'hv', page: '2' }, SETTLE_TIMEOUT);
		await expectPagerLabel(page, 'Page 2 of 2');
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();

		await page.goto('/tasks?query=task&window=all&page=3');
		await waitForHydration(page);
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–120 of 120')).toBeVisible();
		fixture.state.tasks = makeTasks(100);
		await page.getByTestId('refresh-data').click();
		await expectUrlParams(
			page,
			{ query: 'task', window: 'all', page: '2' },
			SETTLE_TIMEOUT
		);
		await expectPagerLabel(page, 'Page 2 of 2');
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();
	});

	test('successful refresh after an error canonicalizes out-of-range inventory URLs', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		const cases: {
			failKey: 'failVms' | 'failNodes' | 'failTasks';
			href: string;
			expected: Record<string, string | null>;
			range: string;
		}[] = [
			{
				failKey: 'failVms',
				href: '/vms?query=web&page=999',
				expected: { query: 'web', page: '3' },
				range: 'Showing 101–105 of 105'
			},
			{
				failKey: 'failNodes',
				href: '/nodes?query=hv&page=999',
				expected: { query: 'hv', page: '3' },
				range: 'Showing 101–120 of 120'
			},
			{
				failKey: 'failTasks',
				href: '/tasks?query=task&window=all&page=999',
				expected: { query: 'task', window: 'all', page: '3' },
				range: 'Showing 101–120 of 120'
			}
		];

		for (const entry of cases) {
			fixture.state[entry.failKey] = true;
			await page.goto(entry.href);
			await waitForHydration(page);
			await expect(page.getByText('Infrastructure communication failure')).toBeVisible();
			await expect(page.getByTestId('inventory-pager')).toHaveCount(0);
			await expectUrlParams(page, { page: '999' });

			fixture.state[entry.failKey] = false;
			await page.getByTestId('refresh-data').click();
			await expectUrlParams(page, entry.expected, SETTLE_TIMEOUT);
			await expectPagerLabel(page, 'Page 3 of 3');
			await expect(page.getByText(entry.range)).toBeVisible();
		}
	});

	test('repeated clamping during a pending canonical replacement rewrites the URL again', async ({
		page
	}) => {
		const fixture = createFixture();
		let shrunk = false;
		fixture.state.onListResponse = (kind, request) => {
			if (kind === 'tasks' && request.page === 3 && !shrunk) {
				shrunk = true;
				fixture.state.tasks = makeTasks(100);
			}
		};
		await installInventoryFixture(page, fixture);

		await page.goto('/tasks?query=task&window=all&page=999');
		await waitForHydration(page);
		await expectUrlParams(
			page,
			{ query: 'task', window: 'all', page: '2' },
			SETTLE_TIMEOUT
		);
		await expectPagerLabel(page, 'Page 2 of 2');
		await expect(page.getByText('Showing 51–100 of 100')).toBeVisible();
	});

	test('stale canonical rewrite does not rewrite a destination route after navigating away', async ({
		page
	}) => {
		const fixture = createFixture();
		let taskPage3Requests = 0;
		let releaseCanonicalTask!: () => void;
		const canonicalTaskGate = new Promise<void>((resolve) => {
			releaseCanonicalTask = resolve;
		});
		let refreshApplied = false;
		let resolveRefreshApplied!: () => void;
		const refreshTaskGate = new Promise<void>((resolve) => {
			resolveRefreshApplied = resolve;
		});
		fixture.state.beforeListResponse = async (kind, request) => {
			if (kind !== 'tasks' || request.page !== 3 || (request.page_size ?? 50) !== 50) return;
			taskPage3Requests += 1;
			if (taskPage3Requests === 2) await canonicalTaskGate;
		};
		fixture.state.onListResponse = (kind, request) => {
			if (
				kind === 'tasks' &&
				request.page === 3 &&
				(request.page_size ?? 50) === 50 &&
				taskPage3Requests >= 3 &&
				!refreshApplied
			) {
				refreshApplied = true;
				resolveRefreshApplied();
			}
		};
		await installInventoryFixture(page, fixture);

		await page.goto('/tasks?query=task&window=all&page=999');
		await waitForHydration(page);
		await expect.poll(() => taskPage3Requests).toBe(2);

		// Queue a live refresh while the canonical replacement is in flight so a
		// duplicate transform is waiting behind the pending navigation.
		await page.getByTestId('refresh-data').click();
		await refreshTaskGate;
		await page.evaluate(
			() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
		);

		await navigateClientSide(page, '/vms');
		await expect.poll(() => new URL(page.url()).pathname).toBe('/vms');
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		await expectPagerLabel(page, 'Page 1 of 3');
		const tasksBeforeRelease = listRequests(fixture.requests.tasks).filter(
			(request) => request.page === 3
		).length;
		releaseCanonicalTask();
		await page.waitForTimeout(250);

		expect(new URL(page.url()).pathname).toBe('/vms');
		expect(new URL(page.url()).searchParams.get('page')).toBeNull();
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		expect(
			listRequests(fixture.requests.tasks).filter((request) => request.page === 3)
		).toHaveLength(tasksBeforeRelease);
	});

	test('superseded canonical rewrite does not preempt an in-flight navigation to another route', async ({
		page
	}) => {
		const fixture = createFixture();
		let taskPage3Requests = 0;
		let releaseCanonicalTask!: () => void;
		const canonicalTaskGate = new Promise<void>((resolve) => {
			releaseCanonicalTask = resolve;
		});
		let refreshApplied = false;
		let resolveRefreshApplied!: () => void;
		const refreshTaskGate = new Promise<void>((resolve) => {
			resolveRefreshApplied = resolve;
		});
		let holdVmsDestination = false;
		let releaseVmsDestination!: () => void;
		const vmsDestinationGate = new Promise<void>((resolve) => {
			releaseVmsDestination = resolve;
		});
		fixture.state.beforeListResponse = async (kind, request) => {
			if (kind === 'tasks' && request.page === 3 && (request.page_size ?? 50) === 50) {
				taskPage3Requests += 1;
				if (taskPage3Requests === 2) await canonicalTaskGate;
			}
			if (
				kind === 'vms' &&
				holdVmsDestination &&
				request.page === 1 &&
				(request.page_size ?? 50) === 50
			) {
				holdVmsDestination = false;
				await vmsDestinationGate;
			}
		};
		fixture.state.onListResponse = (kind, request) => {
			if (
				kind === 'tasks' &&
				request.page === 3 &&
				(request.page_size ?? 50) === 50 &&
				taskPage3Requests >= 3 &&
				!refreshApplied
			) {
				refreshApplied = true;
				resolveRefreshApplied();
			}
		};
		await installInventoryFixture(page, fixture);

		await page.goto('/tasks?query=task&window=all&page=999');
		await waitForHydration(page);
		await expect.poll(() => taskPage3Requests).toBe(2);
		await page.getByTestId('refresh-data').click();
		await refreshTaskGate;
		await page.evaluate(
			() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
		);

		const vmsRequestsBefore = fixture.requests.vms.length;
		holdVmsDestination = true;
		await navigateClientSide(page, '/vms');
		await expect.poll(() => fixture.requests.vms.length).toBeGreaterThan(vmsRequestsBefore);
		const tasksBeforeRelease = listRequests(fixture.requests.tasks).filter(
			(request) => request.page === 3
		).length;

		// Let the old canonical navigation reject while the destination route is
		// still loading and the browser URL still points at the old route.
		releaseCanonicalTask();
		await page.waitForTimeout(250);
		expect(
			listRequests(fixture.requests.tasks).filter((request) => request.page === 3)
		).toHaveLength(tasksBeforeRelease);

		releaseVmsDestination();
		await expect.poll(() => new URL(page.url()).pathname).toBe('/vms');
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		await expectPagerLabel(page, 'Page 1 of 3');
		expect(
			listRequests(fixture.requests.tasks).filter((request) => request.page === 3)
		).toHaveLength(tasksBeforeRelease);
	});

	for (const scenario of [
		{
			name: 'query change',
			destination: '/tasks?query=missing&window=all',
			expected: { query: 'missing', window: 'all', page: null }
		},
		{
			name: 'page change',
			destination: '/tasks?query=task&window=all&page=2',
			expected: { query: 'task', window: 'all', page: '2' }
		}
	] as const) {
		test(`stale canonical rewrite does not rewrite a same-route error URL after a ${scenario.name}`, async ({
			page
		}) => {
			const fixture = createFixture();
			let taskPage3Requests = 0;
			let releaseCanonicalTask!: () => void;
			const canonicalTaskGate = new Promise<void>((resolve) => {
				releaseCanonicalTask = resolve;
			});
			let refreshApplied = false;
			let resolveRefreshApplied!: () => void;
			const refreshTaskGate = new Promise<void>((resolve) => {
				resolveRefreshApplied = resolve;
			});
			fixture.state.beforeListResponse = async (kind, request) => {
				if (kind !== 'tasks' || request.page !== 3 || (request.page_size ?? 50) !== 50) return;
				taskPage3Requests += 1;
				if (taskPage3Requests === 2) await canonicalTaskGate;
			};
			fixture.state.onListResponse = (kind, request) => {
				if (
					kind === 'tasks' &&
					request.page === 3 &&
					(request.page_size ?? 50) === 50 &&
					taskPage3Requests >= 3 &&
					!refreshApplied
				) {
					refreshApplied = true;
					resolveRefreshApplied();
				}
			};
			await installInventoryFixture(page, fixture);

			await page.goto('/tasks?query=task&window=all&page=999');
			await waitForHydration(page);
			await expect.poll(() => taskPage3Requests).toBe(2);

			// Queue a live refresh while the canonical replacement is in flight so a
			// duplicate transform is waiting behind the pending navigation.
			await page.getByTestId('refresh-data').click();
			await refreshTaskGate;
			await page.evaluate(
				() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
			);

			// Navigate within /tasks to a URL that settles in the error state while
			// the old canonical replacement is still pending.
			fixture.state.failTasks = true;
			await navigateClientSide(page, scenario.destination);
			await expect(page.getByText('Infrastructure communication failure')).toBeVisible();
			await expectUrlParams(page, scenario.expected, SETTLE_TIMEOUT);
			const tasksAfterDestinationError = listRequests(fixture.requests.tasks).length;

			// Release the stale canonical navigation. Its queued transform must not
			// rewrite the error URL or issue another task request.
			fixture.state.failTasks = false;
			releaseCanonicalTask();
			await page.waitForTimeout(300);

			await expectUrlParams(page, scenario.expected);
			await expect(page.getByText('Infrastructure communication failure')).toBeVisible();
			expect(listRequests(fixture.requests.tasks)).toHaveLength(tasksAfterDestinationError);
		});
	}

	test('route intent and page recovery compose and consume the intent', async ({ page }) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/vms?create=1&page=999');
		await waitForHydration(page);
		await expect(page.getByText(/Create instance — Step 1 of 3/i)).toBeVisible();
		await expectCanonicalUrlParams(page, { create: null, page: '3' });
		await expect
			.poll(
				() => {
					const url = new URL(page.url());
					return url.pathname + url.search;
				},
				{ timeout: SETTLE_TIMEOUT }
			)
			.toBe('/vms?page=3');
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–120 of 120')).toBeVisible();

		// Reloading the canonical URL must not reopen or leave create=1 behind.
		await page.reload();
		await waitForHydration(page);
		await expectCanonicalUrlParams(page, { create: null, page: '3' });
		await expect(page.getByText(/Create instance — Step 1 of 3/i)).toHaveCount(0);
		await expectPagerLabel(page, 'Page 3 of 3');

		await page.goto('/vms?create=1&page=1');
		await waitForHydration(page);
		await expect(page.getByText(/Create instance — Step 1 of 3/i)).toBeVisible();
		await expectCanonicalUrlParams(page, { create: null, page: null });
		await expect
			.poll(
				() => {
					const url = new URL(page.url());
					return url.pathname + url.search;
				},
				{ timeout: SETTLE_TIMEOUT }
			)
			.toBe('/vms');
		await expectPagerLabel(page, 'Page 1 of 3');
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();
	});

	test('canonicalized recovery entries retain history metadata for back/forward', async ({
		page
	}) => {
		const fixture = createFixture();
		fixture.state.vms = makeVms(101);
		fixture.state.nodes = makeNodes(101);
		fixture.state.tasks = makeTasks(101);
		await installInventoryFixture(page, fixture);

		await page.goto('/vms?query=web&sort=name&dir=asc');
		await waitForHydration(page);
		await expectPagerLabel(page, 'Page 1 of 3');
		await navigateClientSide(page, '/vms?query=web&page=999');
		await expectCanonicalUrlParams(page, { query: 'web', page: '3', sort: null, dir: null });
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		await page.goBack();
		await expectCanonicalUrlParams(page, { query: 'web', page: null, sort: 'name', dir: 'asc' });
		await expectPagerLabel(page, 'Page 1 of 3');
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		const vmsBeforeForward = listRequests(fixture.requests.vms).length;
		await page.goForward();
		await expectCanonicalUrlParams(page, { query: 'web', page: '3' });
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		expect(
			listRequests(fixture.requests.vms)
				.slice(vmsBeforeForward)
				.map((request) => request.page ?? 1)
		).not.toContain(999);

		await page.goto('/nodes?query=hv&sort=cpu&dir=desc');
		await waitForHydration(page);
		await expectPagerLabel(page, 'Page 1 of 3');
		await navigateClientSide(page, '/nodes?query=hv&sort=cpu&dir=desc&page=999');
		await expectCanonicalUrlParams(page, { query: 'hv', sort: 'cpu', dir: 'desc', page: '3' });
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		await page.goBack();
		await expectCanonicalUrlParams(page, { query: 'hv', sort: 'cpu', dir: 'desc', page: null });
		await expectPagerLabel(page, 'Page 1 of 3');
		const nodesBeforeForward = listRequests(fixture.requests.nodes).length;
		await page.goForward();
		await expectCanonicalUrlParams(page, { query: 'hv', sort: 'cpu', dir: 'desc', page: '3' });
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		expect(
			listRequests(fixture.requests.nodes)
				.slice(nodesBeforeForward)
				.map((request) => request.page ?? 1)
		).not.toContain(999);

		await page.goto('/tasks?query=task&window=7d&sort=started_unix_ms&dir=desc');
		await waitForHydration(page);
		await expectPagerLabel(page, 'Page 1 of 3');
		await navigateClientSide(
			page,
			'/tasks?query=task&window=7d&sort=started_unix_ms&dir=desc&page=999'
		);
		await expectCanonicalUrlParams(page, {
			query: 'task',
			window: '7d',
			sort: 'started_unix_ms',
			dir: 'desc',
			page: '3'
		});
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		await page.goBack();
		await expectCanonicalUrlParams(page, {
			query: 'task',
			window: '7d',
			sort: 'started_unix_ms',
			dir: 'desc',
			page: null
		});
		await expectPagerLabel(page, 'Page 1 of 3');
		const tasksBeforeForward = listRequests(fixture.requests.tasks).length;
		await page.goForward();
		await expectCanonicalUrlParams(page, {
			query: 'task',
			window: '7d',
			sort: 'started_unix_ms',
			dir: 'desc',
			page: '3'
		});
		await expectPagerLabel(page, 'Page 3 of 3');
		await expect(page.getByText('Showing 101–101 of 101')).toBeVisible();
		expect(
			listRequests(fixture.requests.tasks)
				.slice(tasksBeforeForward)
				.map((request) => request.page ?? 1)
		).not.toContain(999);
	});

	test('host inventory controls are keyboard operable, contained at mobile width, and pass axe', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/nodes?query=hv&maintenance=false&sort=cpu&dir=desc');
		await waitForHydration(page);
		await expect(
			page
				.getByRole('region', { name: 'Inventory table' })
				.getByRole('link', { name: 'hv-002', exact: true })
		).toBeVisible();
		await expectAxeClean(page, 'filtered, sorted host inventory');

		const cpuSort = page.getByRole('button', { name: 'CPU capacity', exact: true });
		await cpuSort.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, { sort: 'cpu', dir: 'asc', page: null });
		await expect(
			page.getByRole('columnheader', { name: 'CPU capacity', exact: true })
		).toHaveAttribute('aria-sort', 'ascending');

		const next = page.getByRole('button', { name: 'Next page' });
		await next.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, { page: '2', sort: 'cpu', dir: 'asc' });
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 2');

		const removeMaintenance = page.getByRole('button', { name: 'Remove Maintenance filter' });
		await removeMaintenance.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, { maintenance: null, page: null });
		await expect(page.getByText('Showing 1–50 of 120')).toBeVisible();

		await page.setViewportSize({ width: 390, height: 844 });
		await expectNoHorizontalOverflow(page, 'host inventory at 390px');
		const filterToggle = page.getByRole('button', { name: /Filters/ });
		await filterToggle.click();
		await expect(filterToggle).toHaveAttribute('aria-expanded', 'true');
		await expectNoHorizontalOverflow(page, 'expanded host filters at 390px');
		await expectAxeClean(page, 'host inventory at 390px');
	});

	test('task inventory controls are keyboard operable, contained at mobile width, and pass axe', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/tasks?query=task&window=7d&sort=started_unix_ms&dir=asc');
		await waitForHydration(page);
		await expect(page.getByText('task-120', { exact: true })).toBeVisible();
		await expectAxeClean(page, 'filtered, sorted task inventory');

		const startedSort = page.getByRole('button', { name: 'Started', exact: true });
		await startedSort.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, {
			sort: 'started_unix_ms',
			dir: 'desc',
			page: null
		});
		await expect(
			page.getByRole('columnheader', { name: 'Started', exact: true })
		).toHaveAttribute('aria-sort', 'descending');

		const next = page.getByRole('button', { name: 'Next page' });
		await next.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, { page: '2', sort: 'started_unix_ms', dir: 'desc' });
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 3');

		const searchInput = page.getByRole('textbox', { name: 'Search' });
		await searchInput.focus();
		await page.keyboard.press('ControlOrMeta+a');
		await page.keyboard.press('Backspace');
		await expectUrlParams(page, { query: null, page: null, window: '7d' });
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('');

		await page.setViewportSize({ width: 390, height: 844 });
		await expectNoHorizontalOverflow(page, 'task inventory at 390px');
		const filterToggle = page.getByRole('button', { name: /Filters/ });
		await filterToggle.click();
		await expect(filterToggle).toHaveAttribute('aria-expanded', 'true');
		await expectNoHorizontalOverflow(page, 'expanded task filters at 390px');
		await expectAxeClean(page, 'task inventory at 390px');
	});

	test('inventory controls are keyboard operable, contained at mobile width, and pass axe', async ({
		page
	}) => {
		const fixture = createFixture();
		await installInventoryFixture(page, fixture);

		await page.goto('/vms?query=web&powerState=running&health=healthy&sort=name&dir=asc');
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-001', exact: true })).toBeVisible();
		await expectAxeClean(page, 'filtered, sorted instance inventory');

		const healthSort = page.getByRole('button', { name: 'Health', exact: true });
		await healthSort.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, { sort: 'health', dir: 'asc', page: null });
		await expect(
			page.getByRole('columnheader', { name: 'Health', exact: true })
		).toHaveAttribute('aria-sort', 'ascending');

		const next = page.getByRole('button', { name: 'Next page' });
		await next.focus();
		await page.keyboard.press('Enter');
		await expectUrlParams(page, { page: '2', sort: 'health', dir: 'asc' });
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 3');

		const searchInput = page.getByRole('textbox', { name: 'Search' });
		await searchInput.focus();
		await page.keyboard.press('ControlOrMeta+a');
		await page.keyboard.press('Backspace');
		await expectUrlParams(page, { query: null, page: null, powerState: 'running' });
		await expect(page.getByRole('textbox', { name: 'Search' })).toHaveValue('');

		await page.setViewportSize({ width: 390, height: 844 });
		await expectNoHorizontalOverflow(page, 'instance inventory at 390px');
		await expectAxeClean(page, 'instance inventory at 390px');
	});
});
