import { test, expect, type Page, type Route } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import {
	mockImages,
	mockNetworks,
	mockNodes,
	mockOverview,
	waitForHydration
} from './helpers';

type VmRecord = {
	vm_id: string;
	name: string;
	node_id: string;
	power_state: string;
	desired_power_state: string;
	observed_power_state: string | null;
	power_state_source: 'observed' | 'desired' | 'authority' | 'unknown';
	health: string;
	cpu: string;
	memory: string;
	volume_count: number;
	nic_count: number;
	last_task: string;
	alerts: number;
};

type ListRequest = {
	page?: number;
	page_size?: number;
	filters?: Record<string, string>;
	sort?: { field: string; direction: 'asc' | 'desc' };
};

type MutationRequest = {
	vm_id?: string;
	action?: string;
	force?: boolean;
	[key: string]: unknown;
};

type Fixture = {
	state: {
		vms: VmRecord[];
		mutate?: (request: MutationRequest, route: Route, attempt: number) => Promise<void> | void;
		streamBody: Promise<string> | null;
	};
	requests: {
		list: ListRequest[];
		mutations: MutationRequest[];
	};
	taskCounts: Map<string, number>;
};

const pad3 = (value: number) => String(value).padStart(3, '0');

function vm(
	vmId: string,
	name: string,
	observed: string | null,
	overrides: Partial<VmRecord> = {}
): VmRecord {
	const projected = observed ? observed.toLowerCase() : 'running';
	return {
		vm_id: vmId,
		name,
		node_id: 'node-1',
		power_state: projected,
		desired_power_state: projected,
		observed_power_state: observed ? observed.toLowerCase() : null,
		power_state_source: observed ? 'observed' : 'desired',
		health: 'healthy',
		cpu: '2',
		memory: '4 GB',
		volume_count: 1,
		nic_count: 1,
		last_task: 'created',
		alerts: 0,
		...overrides
	};
}

function makeVmList(count = 55): VmRecord[] {
	return Array.from({ length: count }, (_, index) => {
		const n = index + 1;
		return vm(
			`vm-${pad3(n)}`,
			`web-${pad3(n)}`,
			n % 2 === 0 ? 'running' : 'stopped',
			{ node_id: n % 3 === 0 ? 'node-2' : 'node-1', cpu: String(2 + (n % 8)) }
		);
	});
}

function createFixture(vms: VmRecord[]): Fixture {
	return {
		state: { vms, streamBody: null },
		requests: { list: [], mutations: [] },
		taskCounts: new Map()
	};
}

function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((res) => {
		resolve = res;
	});
	return { promise, resolve };
}

async function json(route: Route, status: number, body: unknown) {
	await route.fulfill({
		status,
		contentType: 'application/json',
		body: JSON.stringify(body)
	});
}

function listResponse(vms: VmRecord[], request: ListRequest) {
	const filters = request.filters ?? {};
	const applied: Record<string, string> = {};
	let records = [...vms];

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

	const sort = request.sort?.field
		? request.sort
		: { field: 'vm_id', direction: 'asc' as const };
	records.sort((a, b) => {
		const left = String((a as Record<string, unknown>)[sort.field] ?? '');
		const right = String((b as Record<string, unknown>)[sort.field] ?? '');
		const cmp = left.localeCompare(right, undefined, { numeric: true });
		return sort.direction === 'desc' ? -cmp : cmp;
	});

	const page = Math.max(1, Math.trunc(Number(request.page) || 1));
	const pageSize = Math.max(1, Math.min(200, Math.trunc(Number(request.page_size) || 50)));
	const totalItems = records.length;
	const totalPages = Math.max(1, Math.ceil(totalItems / pageSize));
	const start = (page - 1) * pageSize;
	return {
		items: records.slice(start, start + pageSize),
		page: { page, page_size: pageSize, total_items: totalItems, total_pages: totalPages },
		filters: { applied },
		sort
	};
}

async function loginAsRole(page: Page, role: string) {
	await page.context().addCookies([
		{ name: 'chv_logged_in', value: '1', domain: 'localhost', path: '/', sameSite: 'Strict' },
		{ name: 'chv_role', value: role, domain: 'localhost', path: '/', sameSite: 'Strict' }
	]);
}

async function installBulkFixture(
	page: Page,
	fixture: Fixture,
	options: { role?: string } = {}
) {
	await loginAsRole(page, options.role ?? 'admin');
	await page.route(/\/v1\/overview$/, (route) => json(route, 200, mockOverview));
	await page.route(/\/v1\/nodes$/, (route) => json(route, 200, mockNodes));
	await page.route(/\/v1\/images$/, (route) => json(route, 200, mockImages));
	await page.route(/\/v1\/networks$/, (route) => json(route, 200, mockNetworks));
	await page.route(/\/v1\/volumes$/, (route) =>
		json(route, 200, {
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		})
	);
	await page.route(/\/v1\/monitoring\/alerts$/, (route) =>
		json(route, 200, { incidents: [], total: 0 })
	);

	await page.route(/\/v1\/vms$/, async (route) => {
		const request = (route.request().postDataJSON() ?? {}) as ListRequest;
		fixture.requests.list.push(request);
		await json(route, 200, listResponse(fixture.state.vms, request));
	});

	await page.route(/\/v1\/vms\/mutate$/, async (route) => {
		const request = (route.request().postDataJSON() ?? {}) as MutationRequest;
		fixture.requests.mutations.push(request);
		const attempt = fixture.requests.mutations.length;
		if (fixture.state.mutate) {
			await fixture.state.mutate(request, route, attempt);
			return;
		}
		const vmId = request.vm_id ?? 'unknown';
		const count = (fixture.taskCounts.get(vmId) ?? 0) + 1;
		fixture.taskCounts.set(vmId, count);
		await json(route, 200, {
			accepted: true,
			task_id: `task-${request.action}-${vmId}-${count}`,
			vm_id: vmId,
			summary: `${request.action} accepted`
		});
	});

	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		if (fixture.state.streamBody) {
			const body = await fixture.state.streamBody;
			await route.fulfill({
				status: 200,
				headers: { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' },
				body
			});
			return;
		}
		await route.fulfill({ status: 204, body: '' });
	});
	await page.route(/\/v1\/tasks$/, (route) =>
		json(route, 200, {
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		})
	);
	await page.route(/\/v1\/tasks\/get$/, (route) =>
		json(route, 404, { message: 'task not found', code: 'NOT_FOUND' })
	);
}

async function gotoInstances(page: Page) {
	await page.goto('/vms');
	await waitForHydration(page);
}

function rowCheckbox(page: Page, vmId: string, name: string) {
	return page.getByRole('checkbox', { name: `Select ${name} (${vmId})` });
}

async function selectRows(page: Page, rows: Array<{ vmId: string; name: string }>) {
	for (const row of rows) {
		await rowCheckbox(page, row.vmId, row.name).check();
	}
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
	expect(overflow.body, `${label}: body scroll width`).toBeLessThanOrEqual(
		overflow.viewport + 1
	);
}

async function expectUrlParams(page: Page, expected: Record<string, string | null>) {
	await expect
		.poll(() => {
			const params = new URL(page.url()).searchParams;
			return Object.fromEntries(Object.keys(expected).map((key) => [key, params.get(key)]));
		})
		.toEqual(expected);
}

test.describe('Bounded bulk instance actions (#1129)', () => {
	test.describe.configure({ timeout: 90_000 });

	test('start shows scope, mixed eligibility, UX10 confirmation, and one pending request per eligible instance', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'running'),
			vm('vm-3', 'web-003', 'paused'),
			vm('vm-4', 'web-004', 'failed')
		]);
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await selectRows(page, [
			{ vmId: 'vm-1', name: 'web-001' },
			{ vmId: 'vm-2', name: 'web-002' },
			{ vmId: 'vm-3', name: 'web-003' }
		]);

		await expect(page.getByTestId('bulk-selected-count')).toHaveText(
			'3 instances selected on this page'
		);
		const selectedIds = await page
			.getByTestId('bulk-selected-id')
			.allTextContents();
		expect(selectedIds).toEqual(['vm-1', 'vm-2', 'vm-3']);
		await expect(page.getByTestId('bulk-scope-note')).toContainText(
			'Page scope: page 1 of 1 (4 instances matching in total)'
		);
		await expect(page.getByTestId('bulk-scope-note')).toContainText(
			'not all matching instances and not other pages'
		);

		await expect(page.getByTestId('bulk-preflight-start')).toHaveAttribute('data-eligible', '2');
		await expect(page.getByTestId('bulk-preflight-start')).toHaveAttribute('data-skipped', '1');
		await expect(page.getByTestId('bulk-eligible-start')).toContainText('web-001 (vm-1)');
		await expect(page.getByTestId('bulk-eligible-start')).toContainText('web-003 (vm-3)');
		await expect(page.getByTestId('bulk-skipped-start')).toContainText('Already running');
		await expect(page.getByTestId('bulk-preflight-shutdown')).toHaveAttribute(
			'data-eligible',
			'2'
		);
		await expect(page.getByTestId('bulk-skipped-shutdown')).toContainText(
			'Instance is stopped'
		);

		await page.getByTestId('bulk-start-button').click();
		const dialog = page.getByRole('dialog');
		await expect(
			dialog.getByRole('heading', { name: 'Start instance for 3 instances?' })
		).toBeVisible();
		await expect(dialog.getByTestId('bulk-dialog-warning')).toContainText(
			'Starts each eligible selected instance'
		);
		await expect(dialog.getByTestId('bulk-dialog-warning')).toContainText(
			'does not affect unselected instances, other pages, or all matching instances'
		);
		await expect(dialog.getByTestId('bulk-dialog-scope')).toContainText(
			'only the 3 instances explicitly selected on this page'
		);
		await expect(dialog.getByTestId('bulk-dialog-eligible')).toContainText('web-001');
		await expect(dialog.getByTestId('bulk-dialog-eligible')).toContainText('web-003');
		await expect(dialog.getByTestId('bulk-dialog-eligible')).not.toContainText('web-002');
		await expect(dialog.getByTestId('bulk-dialog-skipped')).toContainText('Already running');
		await expect(dialog.getByTestId('bulk-dialog-stop-note')).toContainText(
			/accepted\s+tasks continue and are not cancelled/i
		);
		await expect(page.getByTestId('bulk-confirm-cancel')).toBeFocused();

		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);
		expect(fixture.requests.mutations).toHaveLength(0);

		await page.getByTestId('bulk-start-button').click();
		await page.getByTestId('bulk-confirm-submit').click();

		await expect.poll(() => fixture.requests.mutations.length).toBe(2);
		expect(fixture.requests.mutations).toEqual(
			expect.arrayContaining([
				expect.objectContaining({ vm_id: 'vm-1', action: 'start', force: false }),
				expect.objectContaining({ vm_id: 'vm-3', action: 'start', force: false })
			])
		);
		for (const mutation of fixture.requests.mutations) {
			expect(mutation).toMatchObject({ action: 'start', force: false });
		}

		await expect(page.getByTestId('bulk-action-results')).toBeVisible();
		await expect(page.getByTestId('bulk-results-headline')).toHaveText(
			'Accepted — pending completion'
		);
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(2);
		for (const item of await page.getByTestId('bulk-result-item').all()) {
			await expect(item).toHaveAttribute('data-phase', 'accepted');
			await expect(item).toContainText('Accepted — pending');
		}
		const links = await page
			.getByTestId('bulk-result-task-link')
			.evaluateAll((elements) => elements.map((element) => element.getAttribute('href')));
		expect(links.sort()).toEqual(['/tasks/task-start-vm-1-1', '/tasks/task-start-vm-3-1'].sort());
		await expect(page.locator('.toast--success')).toHaveCount(0);
	});

	test('graceful shutdown maps to stop force:false and never force power-off', async ({ page }) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'running'),
			vm('vm-2', 'web-002', 'running'),
			vm('vm-3', 'web-003', 'stopped')
		]);
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await page.getByTestId('bulk-shutdown-button').click();
		const dialog = page.getByRole('dialog');
		await expect(
			dialog.getByRole('heading', { name: 'Shutdown instance for 3 instances?' })
		).toBeVisible();
		await expect(dialog.getByTestId('bulk-dialog-warning')).toContainText('graceful guest shutdown');
		await expect(dialog.getByTestId('bulk-dialog-warning')).toContainText(
			'not a force power-off'
		);
		await dialog.getByTestId('bulk-confirm-submit').click();

		await expect.poll(() => fixture.requests.mutations.length).toBe(2);
		expect(fixture.requests.mutations).toEqual(
			expect.arrayContaining([
				expect.objectContaining({ vm_id: 'vm-1', action: 'stop', force: false }),
				expect.objectContaining({ vm_id: 'vm-2', action: 'stop', force: false })
			])
		);
		for (const mutation of fixture.requests.mutations) {
			expect(mutation).toMatchObject({ action: 'stop', force: false });
			expect(mutation.action).not.toBe('force');
			expect(mutation.force).not.toBe(true);
		}
		await expect(page.getByTestId('bulk-action-results')).toBeVisible();
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(2);
	});

	test('partial failure reports mixed outcomes with canonical links and retries only the rejected eligible item', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'stopped'),
			vm('vm-3', 'web-003', 'stopped')
		]);
		const attempts = new Map<string, number>();
		fixture.state.mutate = async (request, route) => {
			const vmId = request.vm_id ?? 'unknown';
			const attempt = (attempts.get(vmId) ?? 0) + 1;
			attempts.set(vmId, attempt);
			if (vmId === 'vm-2' && attempt === 1) {
				await json(route, 409, { message: 'instance busy', code: 'VM_BUSY' });
				return;
			}
			const taskId = vmId === 'vm-2' ? 'task-start-vm-2-retry' : `task-start-${vmId}`;
			await json(route, 200, {
				accepted: true,
				task_id: taskId,
				vm_id: vmId,
				summary: 'start accepted'
			});
		};
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await page.getByTestId('bulk-start-button').click();
		await page.getByTestId('bulk-confirm-submit').click();

		await expect.poll(() => fixture.requests.mutations.length).toBe(3);
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(3);
		await expect(page.getByTestId('bulk-action-results')).toHaveAttribute('data-mixed', 'true');
		await expect(page.getByTestId('bulk-results-headline')).toContainText('Mixed outcomes');
		await expect(page.getByTestId('bulk-results-detail')).toContainText('2 accepted — pending');
		await expect(page.getByTestId('bulk-results-detail')).toContainText('1 rejected');

		const rejected = page.locator('[data-testid="bulk-result-item"][data-vm-id="vm-2"]');
		await expect(rejected).toHaveAttribute('data-phase', 'rejected');
		await expect(rejected).toContainText('Rejected');
		await expect(rejected.getByTestId('bulk-result-error-code')).toHaveText('VM_BUSY');
		await expect(rejected.getByTestId('bulk-result-investigate')).toHaveAttribute(
			'href',
			'/tasks?query=vm-2'
		);
		await expect(rejected.getByTestId('bulk-result-task-link')).toHaveCount(0);
		await expect(page.getByTestId('bulk-result-task-link')).toHaveCount(2);
		await expect(page.getByTestId('bulk-result-retry')).toHaveCount(1);
		await expect(page.getByTestId('bulk-retry-rejected')).toHaveText('Retry 1 instance');

		await rejected.getByTestId('bulk-result-retry').click();
		await expect.poll(() => fixture.requests.mutations.length).toBe(4);
		await expect.poll(() => attempts.get('vm-2')).toBe(2);
		expect(attempts.get('vm-1')).toBe(1);
		expect(attempts.get('vm-3')).toBe(1);
		for (const mutation of fixture.requests.mutations) {
			expect(mutation).toMatchObject({ action: 'start', force: false });
		}

		await expect(rejected).toHaveAttribute('data-phase', 'accepted');
		await expect(rejected).toHaveAttribute('data-attempt', '2');
		await expect(rejected).toContainText('Attempt 2');
		await expect(rejected.getByTestId('bulk-result-task-link')).toHaveAttribute(
			'href',
			'/tasks/task-start-vm-2-retry'
		);
		await expect(page.getByTestId('bulk-results-headline')).toHaveText(
			'Accepted — pending completion'
		);
		await expect(page.getByTestId('bulk-result-retry')).toHaveCount(0);
	});

	test('stopping submissions prevents queued requests while accepted and in-flight work continues', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'stopped'),
			vm('vm-3', 'web-003', 'stopped'),
			vm('vm-4', 'web-004', 'stopped'),
			vm('vm-5', 'web-005', 'stopped')
		]);
		const gates: Array<() => void> = [];
		fixture.state.mutate = async (request, route) => {
			const vmId = request.vm_id ?? 'unknown';
			await new Promise<void>((resolve) => gates.push(resolve));
			await json(route, 200, {
				accepted: true,
				task_id: `task-start-${vmId}`,
				vm_id: vmId,
				summary: 'start accepted'
			});
		};
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await page.getByTestId('bulk-start-button').click();
		await page.getByTestId('bulk-confirm-submit').click();

		await expect.poll(() => fixture.requests.mutations.length).toBe(3);
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(5);
		await expect(page.getByTestId('bulk-stop-submissions')).toBeEnabled();
		await expect(page.getByTestId('bulk-stop-note')).toContainText(
			'only prevents queued requests from being sent'
		);

		await page.getByTestId('bulk-stop-submissions').click();
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="not-submitted"]')
		).toHaveCount(2);
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="submitting"]')
		).toHaveCount(3);
		await page.waitForTimeout(200);
		expect(fixture.requests.mutations).toHaveLength(3);

		while (gates.length > 0) gates.shift()?.();
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="accepted"]')
		).toHaveCount(3);
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="not-submitted"]')
		).toHaveCount(2);
		expect(fixture.requests.mutations).toHaveLength(3);
		const sentIds = fixture.requests.mutations.map((mutation) => mutation.vm_id).sort();
		expect(sentIds).toEqual(['vm-1', 'vm-2', 'vm-3']);
		const skipped = page.locator(
			'[data-testid="bulk-result-item"][data-phase="not-submitted"]'
		);
		for (const item of await skipped.all()) {
			await expect(item).toContainText('No request was sent');
			await expect(item).toContainText(/accepted work continues/i);
		}
		await expect(page.getByTestId('bulk-results-headline')).toContainText('Mixed outcomes');
	});

	test('selection clears on page, sort, and filter URL changes while preserving URL state', async ({
		page
	}) => {
		const fixture = createFixture(makeVmList(55));
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 2');
		await rowCheckbox(page, 'vm-001', 'web-001').check();
		await expect(page.getByTestId('bulk-selected-count')).toHaveText(
			'1 instance selected on this page'
		);
		await expect(page.getByTestId('bulk-scope-note')).toContainText(
			'Page scope: page 1 of 2 (55 instances matching in total)'
		);

		await page.getByRole('button', { name: 'Next page' }).click();
		await expectUrlParams(page, { page: '2' });
		await expect(page.getByRole('link', { name: 'web-051', exact: true })).toBeVisible();
		await expect(page.getByTestId('bulk-action-bar')).toHaveCount(0);

		await page.getByRole('button', { name: 'Previous page' }).click();
		await expectUrlParams(page, { page: null });
		await rowCheckbox(page, 'vm-001', 'web-001').check();
		await expect(page.getByTestId('bulk-action-bar')).toBeVisible();

		await page.getByRole('button', { name: 'vCPUs', exact: true }).click();
		await expectUrlParams(page, { sort: 'cpu', dir: 'asc', page: null });
		await expect(page.getByRole('columnheader', { name: 'vCPUs', exact: true })).toHaveAttribute(
			'aria-sort',
			'ascending'
		);
		await expect(page.getByTestId('bulk-action-bar')).toHaveCount(0);
		await expect(rowCheckbox(page, 'vm-001', 'web-001')).not.toBeChecked();

		await rowCheckbox(page, 'vm-001', 'web-001').check();
		await expect(page.getByTestId('bulk-action-bar')).toBeVisible();
		await page.getByRole('button', { name: /Filters/ }).click();
		await page.getByLabel('Power', { exact: true }).selectOption('running');
		await expectUrlParams(page, {
			powerState: 'running',
			sort: 'cpu',
			dir: 'asc',
			page: null
		});
		await expect(page.getByText('Power: Running')).toBeVisible();
		await expect(page.getByTestId('bulk-action-bar')).toHaveCount(0);
	});

	test('terminal task updates resolve accepted work without false completion and preserve canonical links', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'stopped')
		]);
		const stream = deferred<string>();
		fixture.state.streamBody = stream.promise;
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await page.getByTestId('bulk-start-button').click();
		await page.getByTestId('bulk-confirm-submit').click();

		await expect(page.getByTestId('bulk-result-item')).toHaveCount(2);
		await expect(page.getByTestId('bulk-results-headline')).toHaveText(
			'Accepted — pending completion'
		);
		for (const item of await page.getByTestId('bulk-result-item').all()) {
			await expect(item).toHaveAttribute('data-phase', 'accepted');
		}

		const eventSuccess = `data: ${JSON.stringify({
			items: [
				{
					task_id: 'task-start-vm-1-1',
					status: 'Succeeded',
					summary: 'StartVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					event_unix_ms: Date.now()
				}
			]
		})}\n\n`;
		const eventFailure = `data: ${JSON.stringify({
			items: [
				{
					task_id: 'task-start-vm-2-1',
					status: 'Failed',
					summary: 'StartVm',
					resource_kind: 'vm',
					resource_id: 'vm-2',
					error_code: 'AGENT_REJECTED',
					error_message: 'vm.sock refused boot',
					event_unix_ms: Date.now()
				}
			]
		})}\n\n`;
		stream.resolve(`${eventSuccess}${eventFailure}`);

		const first = page.locator('[data-testid="bulk-result-item"][data-vm-id="vm-1"]');
		const second = page.locator('[data-testid="bulk-result-item"][data-vm-id="vm-2"]');
		await expect(first).toHaveAttribute('data-phase', 'terminal-success');
		await expect(first).toContainText('Completed');
		await expect(first.getByTestId('bulk-result-task-link')).toHaveAttribute(
			'href',
			'/tasks/task-start-vm-1-1'
		);
		await expect(second).toHaveAttribute('data-phase', 'terminal-failure');
		await expect(second).toContainText('Failed');
		await expect(second.getByTestId('bulk-result-error-code')).toHaveText('AGENT_REJECTED');
		await expect(second.getByTestId('bulk-result-error-message')).toHaveText(
			'vm.sock refused boot'
		);
		await expect(second.getByTestId('bulk-result-task-link')).toHaveAttribute(
			'href',
			'/tasks/task-start-vm-2-1'
		);
		await expect(page.getByTestId('bulk-results-headline')).toHaveText('Mixed outcomes');
		await expect(page.locator('.toast--success')).toHaveCount(1);
		await expect(page.locator('.toast--success')).toContainText('task-start-vm-1-1');
		await expect(page.locator('.toast--success')).not.toContainText('vm-2');
	});

	test('session reset from an auth failure clears selection/results and discards late accepted work', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'stopped')
		]);
		const lateGate = deferred<void>();
		fixture.state.mutate = async (request, route) => {
			const vmId = request.vm_id ?? 'unknown';
			if (vmId === 'vm-1') {
				await json(route, 403, { message: 'forbidden: operator required', code: 'FORBIDDEN' });
				return;
			}
			await lateGate.promise;
			await json(route, 200, {
				accepted: true,
				task_id: 'task-late-vm-2',
				vm_id: vmId,
				summary: 'start accepted'
			});
		};
		await installBulkFixture(page, fixture);
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await page.getByTestId('bulk-start-button').click();
		await page.getByTestId('bulk-confirm-submit').click();
		await expect.poll(() => fixture.requests.mutations.length).toBe(2);

		await expect(page.getByTestId('bulk-action-bar')).toHaveCount(0);
		await expect(page.getByTestId('bulk-action-results')).toHaveCount(0);
		expect(await page.getByRole('checkbox', { name: /^Select web-/ }).count()).toBe(2);
		for (const checkbox of await page.getByRole('checkbox', { name: /^Select web-/ }).all()) {
			await expect(checkbox).not.toBeChecked();
		}

		lateGate.resolve();
		await page.waitForTimeout(300);
		await expect(page.getByTestId('bulk-action-results')).toHaveCount(0);
		await expect(page.getByTestId('bulk-result-task-link')).toHaveCount(0);
		await expect(page.locator('.toast--success')).toHaveCount(0);
		await expect(page.locator('.toast--info')).toHaveCount(0);
	});

	test('viewers see disabled bulk actions with the shared reason and issue no mutations', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'running')
		]);
		await installBulkFixture(page, fixture, { role: 'viewer' });
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await expect(page.getByTestId('bulk-start-button')).toBeDisabled();
		await expect(page.getByTestId('bulk-shutdown-button')).toBeDisabled();
		await expect(page.getByTestId('bulk-skipped-start')).toHaveCount(2);
		const skipped = await page.getByTestId('bulk-skipped-start').allTextContents();
		for (const text of skipped) {
			expect(text).toContain('Requires operator or admin role');
		}
		await expect(page.getByTestId('bulk-preflight-count-start')).toHaveText(
			'0 eligible · 2 skipped'
		);
		expect(fixture.requests.mutations).toHaveLength(0);
		await expect(page.getByTestId('bulk-start-button')).toBeDisabled();
	});

	test('bulk bar, dialog, and results remain accessible and reflow at 1440, 1024, and 390', async ({
		page
	}) => {
		const fixture = createFixture([
			vm('vm-1', 'web-001', 'stopped'),
			vm('vm-2', 'web-002', 'running')
		]);
		await installBulkFixture(page, fixture);
		await page.setViewportSize({ width: 1440, height: 900 });
		await gotoInstances(page);

		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await page.getByTestId('bulk-start-button').click();
		await page.getByTestId('bulk-confirm-submit').click();
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(1);
		await expect(page.getByTestId('bulk-results-headline')).toHaveText(
			'Accepted — pending completion'
		);

		for (const viewport of [
			{ width: 1440, height: 900 },
			{ width: 1024, height: 768 },
			{ width: 390, height: 844 }
		]) {
			await page.setViewportSize(viewport);
			await expectNoHorizontalOverflow(page, `bulk results ${viewport.width}`);
			await expectAxeClean(page, `bulk results ${viewport.width}`);

			await page.getByTestId('bulk-start-button').click();
			await expect(page.getByRole('dialog')).toBeVisible();
			await expectNoHorizontalOverflow(page, `bulk dialog ${viewport.width}`);
			await expectAxeClean(page, `bulk dialog ${viewport.width}`);
			await page.getByTestId('bulk-confirm-cancel').click();
			await expect(page.getByRole('dialog')).toHaveCount(0);
		}
	});
});
