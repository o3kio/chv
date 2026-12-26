import { test, expect, type Locator, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockImages,
	mockNetworks,
	mockNodeDetail,
	mockNodes,
	mockOverview,
	mockVms,
	waitForHydration
} from './helpers';

function vmDetail(overrides: Record<string, unknown> = {}) {
	return {
		summary: {
			vm_id: 'vm-1',
			name: 'web-server',
			node_id: 'node-1',
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: 'running',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4 GB',
			attached_volumes: [],
			attached_nics: [],
			recent_tasks: [],
			snapshot_count: 0,
			...overrides
		}
	};
}

const migrationNodes = {
	items: [
		{ ...mockNodes.items[0], node_id: 'node-1', name: 'hv-01', state: 'TenantReady', schedulable: true },
		{ ...mockNodes.items[0], node_id: 'node-2', name: 'hv-02', state: 'TenantReady', schedulable: true },
		{ ...mockNodes.items[0], node_id: 'node-3', name: 'hv-03', state: 'TenantReady', schedulable: false }
	],
	page: { page: 1, page_size: 50, total_items: 3 },
	filters: { applied: {} }
};

async function baseMocks(
	page: Page,
	options: { vms?: unknown; nodes?: unknown; detail?: unknown } = {}
) {
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes', options.nodes ?? mockNodes);
	await mockApiResponse(page, '**/v1/vms', options.vms ?? mockVms);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await mockApiResponse(page, '**/v1/vms/get', options.detail ?? vmDetail());
	await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
	await mockApiResponse(page, '**/v1/monitoring/history', {
		schema_version: 1,
		target_kind: 'vm',
		target_id: 'vm-1',
		series: [],
		generated_at_ms: Date.now(),
		truncated: false
	});
}

async function captureMutation(
	page: Page,
	pattern: string,
	response: unknown,
	options: {
		delayMs?: number;
		gate?: Promise<void>;
		responseFor?: (body: Record<string, unknown>, index: number) => unknown;
		onResponse?: (body: Record<string, unknown>, index: number) => void;
	} = {}
) {
	const bodies: Array<Record<string, unknown>> = [];
	await page.route(pattern, async (route) => {
		const body = route.request().postDataJSON() as Record<string, unknown>;
		const index = bodies.length;
		bodies.push(body);
		if (options.gate) await options.gate;
		if (options.delayMs && options.delayMs > 0) {
			await new Promise((resolve) => setTimeout(resolve, options.delayMs));
		}
		const resolvedResponse = options.responseFor ? options.responseFor(body, index) : response;
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(resolvedResponse)
		});
		options.onResponse?.(body, index);
	});
	return bodies;
}

async function mockTerminalTaskStream(page: Page) {
	await mockApiResponse(page, '**/v1/tasks', {
		items: [],
		page: { page: 1, page_size: 50, total_items: 0 },
		filters: { applied: {} }
	});
	// Each SSE connection waits for the next event instead of replaying a
	// completed response on every reconnect; once an event is delivered the
	// mock stream stays pending rather than churning reconnect requests.
	let queuedBody: string | null = null;
	const waiting: Array<(body: string) => void> = [];
	const nextBody = () => {
		if (queuedBody !== null) {
			const body = queuedBody;
			queuedBody = null;
			return Promise.resolve(body);
		}
		return new Promise<string>((resolve) => waiting.push(resolve));
	};
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		const body = await nextBody();
		await route.fulfill({
			status: 200,
			headers: {
				'content-type': 'text/event-stream',
				'cache-control': 'no-cache'
			},
			body
		});
	});
	return {
		pushTerminal(task: Record<string, unknown>) {
			const body = `data: ${JSON.stringify({ items: [task] })}\n\n`;
			const resolve = waiting.shift();
			if (resolve) resolve(body);
			else queuedBody = body;
		}
	};
}

async function loginAsRole(page: Page, role: string) {
	await page.context().addCookies([
		{ name: 'chv_logged_in', value: '1', domain: 'localhost', path: '/', sameSite: 'Strict' },
		{ name: 'chv_role', value: role, domain: 'localhost', path: '/', sameSite: 'Strict' }
	]);
}

async function flushPageTasks(page: Page) {
	await page.evaluate(
		() =>
			new Promise<void>((resolve) => {
				const channel = new MessageChannel();
				channel.port1.onmessage = () => resolve();
				channel.port2.postMessage(null);
			})
	);
}

test.describe('Lifecycle action confirmations and copy', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
	});

	test('VM detail deletion uses typed-name confirmation and states retained resources', async ({
		page
	}) => {
		await baseMocks(page);
		const deletes = await captureMutation(page, '**/v1/vms/delete', {
			accepted: true,
			task_id: 'task-delete-1',
			vm_id: 'vm-1',
			summary: 'Delete VM accepted'
		});

		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		await page.getByRole('button', { name: 'More actions' }).click();
		await page.getByRole('menuitem', { name: 'Delete' }).click();

		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: /Delete instance "web-server"/ })).toBeVisible();
		await expect(dialog.getByText(/ID vm-1/)).toBeVisible();
		await expect(
			dialog.getByText('Instance configuration and runtime state')
		).toBeVisible();
		await expect(dialog.getByText(/Network attachments and guest DHCP reservation/)).toBeVisible();
		await expect(
			dialog.getByText(/Attached volumes and disks stay intact until you explicitly delete them/)
		).toBeVisible();
		await expect(dialog.getByText(/retry\/idempotency tombstone/)).toBeVisible();
		await expect(dialog).toContainText(/no automatic\s+rollback/i);
		await expect(dialog.getByText(/Root disk|Cloud-init disk/)).toHaveCount(0);

		const confirm = dialog.getByRole('button', { name: 'Delete instance web-server' });
		await expect(confirm).toBeDisabled();
		await expect(dialog.getByText(/Enter the exact instance name to enable deletion/)).toBeVisible();

		const input = dialog.getByLabel('Type instance name to confirm deletion');
		await input.fill('web');
		await expect(confirm).toBeDisabled();
		await expect(dialog.getByText(/does not match the instance name/)).toBeVisible();

		await input.fill('web-server');
		await expect(confirm).toBeEnabled();
		await confirm.click();

		await expect.poll(() => deletes.length).toBe(1);
		expect(deletes[0]).toMatchObject({ vm_id: 'vm-1', requested_by: 'webui' });
	});

	test('sidebar deletion entry point uses the same typed-name confirmation and payload', async ({
		page
	}) => {
		await baseMocks(page);
		const deletes = await captureMutation(page, '**/v1/vms/delete', {
			accepted: true,
			task_id: 'task-delete-2',
			vm_id: 'vm-1',
			summary: 'Delete VM accepted'
		});

		await page.goto('/vms');
		await page.getByRole('button', { name: 'Actions for instance web-server', exact: true }).click();
		const menu = page.getByRole('menu', { name: 'Actions for instance web-server' });
		await expect(menu).toBeVisible();
		await menu.getByRole('menuitem', { name: 'Delete' }).click();

		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: /Delete instance "web-server"/ })).toBeVisible();
		await expect(dialog.getByText(/ID vm-1/)).toBeVisible();
		await expect(
			dialog.getByText(/Attached volumes and disks stay intact until you explicitly delete them/)
		).toBeVisible();
		await expect(dialog).toContainText(/no automatic\s+rollback/i);

		const confirm = dialog.getByRole('button', { name: 'Delete instance web-server' });
		await expect(confirm).toBeDisabled();
		await dialog.getByLabel('Type instance name to confirm deletion').fill('web-server');
		await expect(confirm).toBeEnabled();
		await confirm.click();

		await expect.poll(() => deletes.length).toBe(1);
		expect(deletes[0]).toMatchObject({ vm_id: 'vm-1', requested_by: 'webui' });
	});

	test('observed Running status badge is passive and not a tab stop', async ({ page }) => {
		await baseMocks(page);
		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		const badge = page.locator('header .domain-status').first();
		await expect(badge).toHaveAttribute('role', 'img');
		await expect(badge).toHaveAttribute('aria-label', /^Power state: running$/i);
		await expect(badge).toHaveAttribute('data-status-icon', 'play');
		const details = await badge.evaluate((element) => ({
			tag: element.tagName,
			tabindex: element.getAttribute('tabindex'),
			interactiveDescendants: element.querySelectorAll(
				'a, button, input, select, textarea, [tabindex]'
			).length
		}));
		expect(details).toEqual({ tag: 'SPAN', tabindex: null, interactiveDescendants: 0 });
		await badge.evaluate((element) => (element as HTMLElement).focus());
		expect(await badge.evaluate((element) => element === document.activeElement)).toBe(false);

		const mutationRequests: string[] = [];
		page.on('request', (request) => {
			if (
				request.url().includes('/v1/') &&
				!['GET', 'HEAD', 'OPTIONS'].includes(request.method())
			) {
				mutationRequests.push(`${request.method()} ${new URL(request.url()).pathname}`);
			}
		});
		const dialog = page.getByRole('dialog');
		const urlBefore = page.url();
		await badge.click();
		await badge.dispatchEvent('keydown', { key: 'Enter' });
		await badge.dispatchEvent('keydown', { key: ' ' });
		await expect(dialog).toHaveCount(0);
		expect(page.url()).toBe(urlBefore);
		expect(mutationRequests).toEqual([]);
	});

	test('Start remains an independently actionable control for a stopped observed instance', async ({
		page
	}) => {
		await baseMocks(page, {
			detail: vmDetail({
				name: 'db-server',
				power_state: 'stopped',
				desired_power_state: 'stopped',
				observed_power_state: 'stopped'
			})
		});
		const mutations = await captureMutation(page, '**/v1/vms/mutate', {
			accepted: true,
			task_id: 'task-start-1',
			vm_id: 'vm-1',
			summary: 'Start accepted'
		});
		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'db-server' })).toBeVisible();
		const badge = page.locator('header .domain-status').first();
		await expect(badge).toHaveAttribute('aria-label', /^Power state: stopped$/i);
		await expect(badge).toHaveAttribute('role', 'img');
		const start = page.locator(
			'[role="group"][aria-label="Power controls"] [data-action-id="start"]'
		);
		await expect(start).toBeEnabled();
		await start.click();
		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({ vm_id: 'vm-1', action: 'start', force: false });
	});

	test('Start pending follows observed Running through controller polling within 5s without reloading', async ({
		page
	}) => {
		const stoppedDetail = vmDetail({
			power_state: 'Stopped',
			desired_power_state: 'Stopped',
			observed_power_state: 'Stopped'
		});
		const runningDetail = vmDetail({
			power_state: 'Running',
			desired_power_state: 'Running',
			observed_power_state: 'Running'
		});
		let currentDetail: unknown = stoppedDetail;
		interface ApiActivity {
			kind: 'list' | 'get';
			state?: 'stopped' | 'running';
			listsCompleted: number;
		}
		const apiActivity: ApiActivity[] = [];
		let listRequests = 0;
		let completedLists = 0;
		let getRequests = 0;
		let completedGets = 0;
		// Control browser timers so the 10 s AppShell inventory poll and the 2 s
		// detail controller cadence are deterministic instead of racing.
		await page.clock.install({ time: new Date('2026-01-01T00:00:00Z') });
		await baseMocks(page, { detail: stoppedDetail });
		// Register after baseMocks so this inventory route takes precedence and can
		// expose list completion to distinguish deferred detail reload timing.
		await page.route('**/v1/vms', async (route) => {
			listRequests += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(mockVms)
			});
			completedLists += 1;
			apiActivity.push({ kind: 'list', listsCompleted: completedLists });
		});
		await page.route('**/v1/vms/get', async (route) => {
			// Snapshot before flipping the fixture so an intercepted request
			// consistently serves the state that was current when it started.
			const detail = currentDetail;
			getRequests += 1;
			const state = detail === stoppedDetail ? 'stopped' : 'running';
			apiActivity.push({ kind: 'get', state, listsCompleted: completedLists });
			await new Promise((resolve) => setTimeout(resolve, 150));
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
			completedGets += 1;
		});
		let completedMutations = 0;
		let releaseMutation!: () => void;
		const mutationGate = new Promise<void>((resolve) => {
			releaseMutation = resolve;
		});
		const mutations = await captureMutation(
			page,
			'**/v1/vms/mutate',
			{
				accepted: true,
				task_id: 'task-start-transition-1',
				vm_id: 'vm-1',
				summary: 'Start accepted'
			},
			{
				// Hold acceptance past the controller's first 2 s poll so that poll
				// cannot be attributed to a mutation-triggered refresh.
				gate: mutationGate,
				onResponse: () => {
					completedMutations += 1;
				}
			}
		);

		await page.goto('/vms/vm-1');
		await waitForHydration(page);
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		const actions = page.locator('[role="group"][aria-label="Power controls"]');
		const start = actions.locator('[data-action-id="start"]');
		const shutdown = actions.locator('[data-action-id="shutdown"]');
		const restart = actions.locator('[data-action-id="restart"]');
		await expect(start).toBeEnabled();
		await expect(shutdown).toBeDisabled();
		await expect(restart).toBeDisabled();
		// Let initial inventory and detail loads settle before counting, then
		// pause fake time so no background poll fires unexpectedly.
		await expect
			.poll(() => completedLists >= 1 && completedGets >= 1, { timeout: 2_000 })
			.toBe(true);
		await flushPageTasks(page);
		await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 250);
		apiActivity.length = 0;
		listRequests = 0;
		completedLists = 0;
		getRequests = 0;
		completedGets = 0;

		let navigations = 0;
		page.on('framenavigated', (frame) => {
			if (frame === page.mainFrame()) navigations += 1;
		});
		const navigationsBefore = navigations;

		await start.click();
		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({ vm_id: 'vm-1', action: 'start', force: false });
		await expect(start).toBeDisabled();

		// First controller poll fires 2 s after the action begins while the
		// mutation response is still held: one detail get, no inventory refresh,
		// and the fixture is still Stopped.
		await page.clock.runFor(2_000);
		await expect.poll(() => getRequests, { timeout: 3_000 }).toBe(1);
		expect(completedMutations).toBe(0);
		expect(listRequests).toBe(0);
		expect(completedLists).toBe(0);
		expect(apiActivity.filter((entry) => entry.kind === 'get')).toEqual([
			{ kind: 'get', state: 'stopped', listsCompleted: 0 }
		]);
		await expect(start).toBeDisabled();

		// Mutation acceptance triggers the immediate inventory + detail refresh.
		releaseMutation();
		await expect.poll(() => completedMutations, { timeout: 2_000 }).toBe(1);
		await expect.poll(() => listRequests, { timeout: 3_000 }).toBeGreaterThanOrEqual(1);
		const listsBeforeDeferred = listRequests;
		await expect
			.poll(
				() =>
					apiActivity.filter(
						(entry) =>
							entry.kind === 'get' &&
							entry.listsCompleted >= 1 &&
							entry.state === 'stopped'
					).length,
				{ timeout: 3_000 }
			)
			.toBeGreaterThanOrEqual(1);
		// Wait for the immediate refresh promise to settle so the deferred timer
		// is registered before advancing fake time.
		await expect.poll(() => getRequests - completedGets, { timeout: 2_000 }).toBe(0);
		await flushPageTasks(page);

		// The deferred mutation refresh runs after 2 s of browser time and starts
		// a second inventory refresh plus a route detail reload; the pending
		// controller poll also fires at the same 2 s cadence.
		const getsBeforeDeferred = getRequests;
		await page.clock.runFor(2_000);
		await expect.poll(() => listRequests, { timeout: 2_000 }).toBeGreaterThan(listsBeforeDeferred);
		await expect
			.poll(() => getRequests, { timeout: 3_000 })
			.toBeGreaterThanOrEqual(getsBeforeDeferred + 2);
		await expect.poll(() => getRequests - completedGets, { timeout: 2_000 }).toBe(0);
		await flushPageTasks(page);
		expect(
			apiActivity.filter((entry) => entry.kind === 'get').every((entry) => entry.state === 'stopped')
		).toBe(true);
		await expect(start).toBeDisabled();
		await expect(shutdown).toBeDisabled();
		await expect(restart).toBeDisabled();

		// No mutation refresh remains pending. Flip to Running; the next 2 s
		// controller poll must request Running and drive the UI transition within
		// 5 s without a page reload or another mutation.
		const getsBeforeFlip = getRequests;
		const flipStartedAt = Date.now();
		currentDetail = runningDetail;
		await page.clock.runFor(2_000);
		await expect
			.poll(() => getRequests, { timeout: 3_000 })
			.toBeGreaterThan(getsBeforeFlip);
		await expect
			.poll(() => apiActivity.some((entry) => entry.kind === 'get' && entry.state === 'running'), {
				timeout: 3_000
			})
			.toBe(true);
		const remainingBudget = Math.max(1_000, 5_000 - (Date.now() - flipStartedAt));
		await expect(shutdown).toBeEnabled({ timeout: remainingBudget });
		await expect(restart).toBeEnabled({ timeout: remainingBudget });
		await expect(start).toBeDisabled();
		expect(Date.now() - flipStartedAt).toBeLessThanOrEqual(5_000);
		expect(mutations.length).toBe(1);
		expect(completedMutations).toBe(1);
		expect(navigations).toBe(navigationsBefore);
	});

	test('Pause and Resume send their own mutations and follow observed transitions without reloading', async ({
		page
	}) => {
		const runningDetail = vmDetail({
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: 'running'
		});
		const pausedDetail = vmDetail({
			power_state: 'paused',
			desired_power_state: 'paused',
			observed_power_state: 'paused'
		});
		let currentDetail: unknown = runningDetail;
		let listRequests = 0;
		let completedLists = 0;
		let getRequests = 0;
		let completedGets = 0;
		await page.clock.install({ time: new Date('2026-01-01T00:00:00Z') });
		await baseMocks(page);
		await page.route('**/v1/vms', async (route) => {
			listRequests += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(mockVms)
			});
			completedLists += 1;
		});
		await page.route('**/v1/vms/get', async (route) => {
			const detail = currentDetail;
			getRequests += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
			completedGets += 1;
		});
		let releaseMutation!: () => void;
		const mutationGate = new Promise<void>((resolve) => {
			releaseMutation = resolve;
		});
		let completedMutations = 0;
		const mutations = await captureMutation(
			page,
			'**/v1/vms/mutate',
			{
				accepted: true,
				task_id: 'task-pause-1',
				vm_id: 'vm-1',
				summary: 'Pause accepted'
			},
			{
				// Hold acceptance so the controller poll can be observed driving the
				// pending state while the mutation response is still in flight.
				gate: mutationGate,
				responseFor: (body) => ({
					accepted: true,
					task_id: body.action === 'resume' ? 'task-resume-1' : 'task-pause-1',
					vm_id: 'vm-1',
					summary: `${body.action} accepted`
				}),
				onResponse: () => {
					completedMutations += 1;
				}
			}
		);

		await page.goto('/vms/vm-1');
		await waitForHydration(page);
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		const group = page.locator('[role="group"][aria-label="Power controls"]');
		const pause = group.locator('[data-action-id="pause"]');
		await expect(pause).toBeEnabled();
		await expect(pause).toHaveAttribute('aria-label', 'Pause');
		await expect
			.poll(() => completedLists >= 1 && completedGets >= 1, { timeout: 2_000 })
			.toBe(true);
		await flushPageTasks(page);
		await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 250);
		listRequests = 0;
		completedLists = 0;
		getRequests = 0;
		completedGets = 0;

		await pause.click();
		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({ vm_id: 'vm-1', action: 'pause', force: false });
		await expect(pause).toHaveAttribute('aria-disabled', 'true');
		await expect(pause).toHaveAttribute('data-pending', 'true');
		await expect(pause.locator('[data-spinner]')).toBeVisible();

		// The controller's 2 s poll observes the still-running fixture while the
		// mutation acceptance is held; the pending spinner must remain.
		await page.clock.runFor(2_000);
		await expect.poll(() => getRequests, { timeout: 3_000 }).toBe(1);
		await expect.poll(() => completedGets, { timeout: 3_000 }).toBe(1);
		await flushPageTasks(page);
		expect(completedMutations).toBe(0);
		await expect(pause).toHaveAttribute('data-pending', 'true');
		await expect(pause.locator('[data-spinner]')).toBeVisible();

		releaseMutation();
		await expect.poll(() => completedMutations, { timeout: 2_000 }).toBe(1);
		expect(mutations.length).toBe(1);

		// Flip the observed fixture to paused; the next controller poll clears
		// pending and swaps Pause for Resume without a full page reload.
		currentDetail = pausedDetail;
		await page.clock.runFor(2_000);
		const resume = group.locator('[data-action-id="resume"]');
		await expect(resume).toBeEnabled({ timeout: 3_000 });
		await flushPageTasks(page);
		await expect(resume).toHaveAttribute('aria-label', 'Resume');
		await expect(group.locator('[data-action-id="pause"]')).toHaveCount(0);
		const dismissToast = page.getByRole('button', { name: 'Dismiss notification' });
		await expect(dismissToast.first()).toBeVisible();
		await dismissToast.first().click();

		await resume.click();
		await expect.poll(() => mutations.length).toBe(2);
		expect(mutations[1]).toMatchObject({ vm_id: 'vm-1', action: 'resume', force: false });
		await expect(resume).toHaveAttribute('aria-disabled', 'true');
		await expect(resume).toHaveAttribute('data-pending', 'true');
		await expect(resume.locator('[data-spinner]')).toBeVisible();

		// The observed fixture is still paused during the next poll, so Resume
		// stays pending until running is observed. Wait for that poll to settle
		// before advancing to the next 2 s tick so the timer is registered.
		const requestsBeforeStillPausedPoll = getRequests;
		await page.clock.runFor(2_000);
		await expect
			.poll(() => getRequests, { timeout: 3_000 })
			.toBe(requestsBeforeStillPausedPoll + 1);
		await expect
			.poll(() => completedGets, { timeout: 3_000 })
			.toBe(requestsBeforeStillPausedPoll + 1);
		await flushPageTasks(page);
		await expect(resume).toHaveAttribute('data-pending', 'true');
		currentDetail = runningDetail;
		await page.clock.runFor(2_000);
		const resumedPause = group.locator('[data-action-id="pause"]');
		await expect(resumedPause).toBeEnabled({ timeout: 3_000 });
		await expect(group.locator('[data-action-id="resume"]')).toHaveCount(0);
		await expect(resumedPause).not.toHaveAttribute('data-pending', 'true');
		await expect(page).toHaveURL(/\/vms\/vm-1$/);
	});

	test('observed power source with no observation never renders as Running on list, detail, or host table', async ({
		page
	}) => {
		const unobservedVm = {
			...mockVms.items[0],
			name: 'unobserved-source',
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: null,
			power_state_source: 'observed',
			health: 'unknown'
		};
		await baseMocks(page, {
			vms: {
				...mockVms,
				items: [unobservedVm],
				page: { page: 1, page_size: 50, total_items: 1 }
			},
			detail: vmDetail({
				name: 'unobserved-source',
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: null,
				power_state_source: 'observed',
				health: 'unknown'
			})
		});
		await page.route('**/v1/nodes/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					...mockNodeDetail,
					hostedVms: [
						{
							vm_id: 'vm-1',
							name: 'unobserved-source',
							power_state: 'running',
							desired_power_state: 'running',
							observed_power_state: null,
							power_state_source: 'observed',
							health: 'unknown',
							cpu: '2',
							memory: '4 GB'
						}
					]
				})
			});
		});

		const expectUnobservedBadge = async (badge: Locator) => {
			await expect(badge).toHaveAttribute('role', 'img');
			await expect(badge).toHaveAttribute('aria-label', 'Power state: Not observed');
			await expect(badge).toHaveAttribute('data-status-icon', 'help');
			await expect(badge).toHaveClass(/status-unknown/);
			await expect(badge).not.toHaveClass(/status-healthy/);
		};

		await page.goto('/vms');
		await waitForHydration(page);
		const listRow = page.getByRole('row').filter({ hasText: 'unobserved-source' });
		await expect(listRow).toContainText('Not observed');
		await expect(listRow).not.toContainText('Running');
		await expectUnobservedBadge(
			listRow.getByRole('img', { name: 'Power state: Not observed' })
		);

		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'unobserved-source' })).toBeVisible();
		const detailBadge = page.locator('.inventory-page > header .domain-status').first();
		await expectUnobservedBadge(detailBadge);
		const actions = page.locator('[role="group"][aria-label="Power controls"]');
		await expect(actions.locator('[data-action-id="start"]')).toBeEnabled();
		await expect(actions.locator('[data-action-id="shutdown"]')).toBeDisabled();
		await expect(actions.locator('[data-action-id="pause"]')).toBeDisabled();
		await expect(page.getByRole('button', { name: 'Console' })).toBeDisabled();

		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01' })).toBeVisible();
		const hostRow = page.getByRole('row').filter({ hasText: 'unobserved-source' });
		await expect(hostRow).toContainText('Not observed');
		await expect(hostRow).not.toContainText('Running');
		await expectUnobservedBadge(
			hostRow.getByRole('img', { name: 'Power state: Not observed' })
		);
	});

	test('observed source uses the observation label and icon when desired-first power_state differs', async ({
		page
	}) => {
		const observedMismatchVm = {
			...mockVms.items[0],
			name: 'observed-mismatch',
			power_state: 'Stopped',
			desired_power_state: 'Stopped',
			observed_power_state: 'Running',
			power_state_source: 'observed',
			health: 'healthy'
		};
		await baseMocks(page, {
			vms: {
				...mockVms,
				items: [observedMismatchVm],
				page: { page: 1, page_size: 50, total_items: 1 }
			},
			detail: vmDetail({
				name: 'observed-mismatch',
				power_state: 'Stopped',
				desired_power_state: 'Stopped',
				observed_power_state: 'Running',
				power_state_source: 'observed',
				health: 'healthy'
			})
		});
		await page.route('**/v1/nodes/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					...mockNodeDetail,
					hostedVms: [
						{
							vm_id: 'vm-1',
							name: 'observed-mismatch',
							power_state: 'Stopped',
							desired_power_state: 'Stopped',
							observed_power_state: 'Running',
							power_state_source: 'observed',
							health: 'healthy',
							cpu: '2',
							memory: '4 GB'
						}
					]
				})
			});
		});

		const expectObservedRunningBadge = async (badge: Locator) => {
			await expect(badge).toHaveAttribute('role', 'img');
			await expect(badge).toHaveAttribute('aria-label', 'Power state: Running');
			await expect(badge).toHaveAttribute('data-status-icon', 'play');
			await expect(badge).toHaveAttribute('data-status-value', 'running');
			await expect(badge).toHaveClass(/status-healthy/);
		};

		await page.goto('/vms');
		await waitForHydration(page);
		const listRow = page.getByRole('row').filter({ hasText: 'observed-mismatch' });
		await expect(listRow).toContainText('Running');
		await expect(listRow).not.toContainText('Stopped');
		await expectObservedRunningBadge(
			listRow.getByRole('img', { name: 'Power state: Running' })
		);

		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'observed-mismatch' })).toBeVisible();
		await expectObservedRunningBadge(
			page.locator('.inventory-page > header .domain-status').first()
		);

		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01' })).toBeVisible();
		const hostRow = page.getByRole('row').filter({ hasText: 'observed-mismatch' });
		await expect(hostRow).toContainText('Running');
		await expect(hostRow).not.toContainText('Stopped');
		await expectObservedRunningBadge(
			hostRow.getByRole('img', { name: 'Power state: Running' })
		);
	});

	test('graceful Shutdown and forced Power Off send distinct stop semantics', async ({ page }) => {
		await baseMocks(page);
		const stream = await mockTerminalTaskStream(page);
		let completedMutations = 0;
		const mutationResponses = [
			{
				accepted: true,
				task_id: 'task-mutate-1',
				vm_id: 'vm-1',
				summary: 'VM mutation accepted'
			},
			{
				accepted: true,
				task_id: 'task-mutate-2',
				vm_id: 'vm-1',
				summary: 'VM mutation accepted'
			}
		];
		const mutations = await captureMutation(
			page,
			'**/v1/vms/mutate',
			mutationResponses[0],
			{
				responseFor: (_body, index) => mutationResponses[Math.min(index, 1)],
				onResponse: () => {
					completedMutations += 1;
				}
			}
		);

		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		const actions = page.locator('[role="group"][aria-label="Power controls"]');
		const shutdown = actions.locator('[data-action-id="shutdown"]');
		const restart = actions.locator('[data-action-id="restart"]');
		await expect(shutdown).toBeEnabled();
		await shutdown.click();
		await expect.poll(() => mutations.length).toBe(1);
		await expect.poll(() => completedMutations).toBe(1);
		expect(mutations[0]).toMatchObject({
			vm_id: 'vm-1',
			action: 'stop',
			force: false
		});
		await expect(shutdown).toBeDisabled();
		await expect(restart).toBeDisabled();

		stream.pushTerminal({
			task_id: 'task-mutate-1',
			status: 'Succeeded',
			summary: 'StopVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			event_unix_ms: Date.now()
		});
		await expect(shutdown).toBeEnabled();

		await page.getByRole('button', { name: 'Power Off' }).click();
		const dialog = page.getByRole('dialog');
		await expect(
			dialog.getByRole('heading', { name: /Power off instance "web-server"/ })
		).toBeVisible();
		await expect(dialog.getByText('Forced hard stop')).toBeVisible();
		await expect(dialog).toContainText(/without a graceful guest shutdown and may cause data\s+loss/);
		await expect(dialog).toContainText(/Use Shutdown for a graceful guest stop/);
		await expect(dialog).toContainText(/Volumes remain attached and are not deleted/);
		expect(mutations.length).toBe(1);

		await dialog.getByRole('button', { name: 'Power off instance web-server' }).click();
		await expect.poll(() => mutations.length).toBe(2);
		expect(mutations[1]).toMatchObject({
			vm_id: 'vm-1',
			action: 'stop',
			force: true
		});
		// The second mutation has its own task id; the first task's terminal
		// success must not satisfy it.
		await expect.poll(() => completedMutations).toBe(2);
		await expect(shutdown).toBeDisabled();
		await expect(restart).toBeDisabled();

		stream.pushTerminal({
			task_id: 'task-mutate-2',
			status: 'Succeeded',
			summary: 'StopVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			event_unix_ms: Date.now()
		});
		await expect(shutdown).toBeEnabled();
		await expect(restart).toBeEnabled();
	});

	test('migration modal shows stop-the-world downtime, docs link, target constraints, and sends pause-first', async ({
		page
	}) => {
		await baseMocks(page, { nodes: migrationNodes });
		const mutations = await captureMutation(page, '**/v1/vms/mutate', {
			accepted: true,
			task_id: 'task-migrate-1',
			vm_id: 'vm-1',
			summary: 'Migration accepted'
		});

		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		await page.getByRole('button', { name: 'More actions' }).click();
		await page.getByRole('menuitem', { name: 'Migrate' }).click();

		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Migrate instance' })).toBeVisible();
		await expect(dialog).toContainText(/paused first and stays paused for\s+the full disk and memory transfer/i);
		await expect(dialog).toContainText(/Full-transfer downtime/i);
		await expect(dialog).toContainText(/live migration is not\s+available/i);
		await expect(dialog.getByText(/#394|#871/)).toHaveCount(0);
		await expect(
			dialog.getByRole('link', { name: /Read migration guidance/i })
		).toHaveAttribute(
			'href',
			'https://github.com/o3kio/chv/blob/main/docs/OPERATIONS.md#maintenance-windows'
		);

		const checkbox = dialog.getByLabel(/Pause-first \(stop-the-world, required\)/i);
		await expect(checkbox).toBeChecked();
		await expect(checkbox).toBeDisabled();
		await expect(dialog).toContainText(
			/Only schedulable hosts ready to accept tenant workloads and other than the current host/i
		);
		const options = dialog.locator('#migrate-target-node option');
		await expect(options).toHaveCount(2);
		await expect(options.nth(1)).toHaveText('hv-02 (node-2)');
		await expect(dialog.getByRole('option', { name: /hv-01/ })).toHaveCount(0);
		await expect(dialog.getByRole('option', { name: /hv-03/ })).toHaveCount(0);

		const migrate = dialog.getByRole('button', { name: 'Migrate instance' });
		await expect(migrate).toBeDisabled();
		await expect(dialog.getByText(/Select a target host to enable Migrate/)).toBeVisible();
		await dialog.locator('#migrate-target-node').selectOption('node-2');
		await expect(migrate).toBeEnabled();
		await migrate.click();

		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({
			vm_id: 'vm-1',
			action: 'migrate',
			target_node_id: 'node-2',
			pause_first: true,
			force: false
		});
		const toast = page.locator('.toast--info');
		await expect(toast).toContainText(/Migrate instance accepted for web-server/i);
		await expect(toast).toContainText('task-migrate-1');
	});

	test('sidebar and VM detail expose identical availability and reasons for an unobserved VM', async ({
		page
	}) => {
		const unobservedList = {
			...mockVms,
			items: [
				{
					...mockVms.items[0],
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: null,
					power_state_source: 'desired'
				}
			],
			page: { page: 1, page_size: 50, total_items: 1 }
		};
		await baseMocks(page, {
			vms: unobservedList,
			detail: vmDetail({
				power_state: 'Running',
				desired_power_state: 'Running',
				observed_power_state: null,
				power_state_source: 'desired'
			})
		});

		await page.goto('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		const detailActions = page.locator('[role="group"][aria-label="Power controls"]');
		await expect(detailActions.locator('[data-action-id="start"]')).toBeEnabled();
		const detailShutdown = detailActions.locator('[data-action-id="shutdown"]');
		await expect(detailShutdown).toBeDisabled();
		await detailShutdown.focus();
		const shutdownTooltipId = await detailShutdown.getAttribute('aria-describedby');
		expect(shutdownTooltipId).toBeTruthy();
		await expect(page.locator(`#${shutdownTooltipId}`)).toHaveClass(/tooltip-open/);
		await expect(page.locator(`#${shutdownTooltipId}`)).toContainText(
			'Shutdown — Power state not observed'
		);
		const detailPowerOff = page.getByRole('button', { name: 'Power Off' });
		await expect(detailPowerOff).toBeDisabled();
		await detailPowerOff.focus();
		const powerOffTooltipId = await detailPowerOff.getAttribute('aria-describedby');
		expect(powerOffTooltipId).toBeTruthy();
		await expect(page.locator(`#${powerOffTooltipId}`)).toContainText(
			'Power Off — Power state not observed'
		);
		await page.getByRole('button', { name: 'More actions' }).click();
		const detailMenu = page.getByRole('menu', { name: /More actions for web-server/ });
		await expect(detailMenu.locator('[data-action-id="delete"]')).toBeEnabled();
		await expect(detailMenu.locator('[data-action-id="migrate"]')).toBeDisabled();
		await expect(detailMenu.locator('[data-action-id="poweroff"]')).toHaveCount(0);
		await expect(detailMenu.getByText('Power state not observed').first()).toBeVisible();
		await page.keyboard.press('Escape');

		await page.getByRole('button', { name: 'Actions for instance web-server', exact: true }).click();
		const sidebarMenu = page.getByRole('menu', { name: 'Actions for instance web-server' });
		await expect(sidebarMenu.locator('[data-action-id="start"]')).toBeEnabled();
		await expect(sidebarMenu.locator('[data-action-id="shutdown"]')).toBeDisabled();
		await expect(sidebarMenu.locator('[data-action-id="delete"]')).toBeEnabled();
		await expect(sidebarMenu.getByText('Power state not observed').first()).toBeVisible();
	});

	test('drain confirmation lists affected instances and sends the graceful-stop opt-in', async ({
		page
	}) => {
		await baseMocks(page);
		const mutations = await captureMutation(page, '**/v1/nodes/mutate', {
			accepted: true,
			task_id: 'task-node-1',
			node_id: 'node-1',
			summary: 'Drain accepted'
		});

		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01', exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Drain host' }).click();

		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Drain host hv-01 (node-1)?' })).toBeVisible();
		await expect(dialog.getByText('Affected instances (2)')).toBeVisible();
		await expect(dialog.getByText(/web-server \(vm-1\) — running/)).toBeVisible();
		await expect(dialog.getByText(/db-server \(vm-2\) — stopped/)).toBeVisible();
		const drainNote = dialog.getByText(/Without the stop opt-in/i);
		await expect(drainNote).toBeVisible();
		await expect(drainNote).toContainText(
			'core-managed hosts keep preflight-refused or Blocked instances running'
		);
		await expect(drainNote).toContainText(
			'preflight-clean migratable instances still follow the re-home path'
		);
		await expect(drainNote).toContainText('Volumes are not deleted');
		await dialog
			.getByLabel(
				/On core-managed hosts, stop opt-in explicitly stops only preflight-refused or Blocked instances/i
			)
			.check();
		await dialog.getByRole('button', { name: 'Drain host', exact: true }).click();

		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({
			node_id: 'node-1',
			action: 'drain',
			allow_workload_stop: true,
			force: false,
			reason: ''
		});
	});

	test('maintenance confirmation explains forcing does not stop instances and requires a reason', async ({
		page
	}) => {
		await baseMocks(page);
		const mutations = await captureMutation(page, '**/v1/nodes/mutate', {
			accepted: true,
			task_id: 'task-node-2',
			node_id: 'node-1',
			summary: 'Maintenance accepted'
		});

		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01', exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Enter maintenance' }).click();

		const dialog = page.getByRole('dialog');
		await expect(
			dialog.getByRole('heading', { name: 'Enter maintenance on hv-01 (node-1)?' })
		).toBeVisible();
		await expect(dialog.getByText(/Forcing does not stop instances/i)).toBeVisible();
		await expect(
			dialog.getByText(/Affected instances may block maintenance unless you force it with a reason/)
		).toBeVisible();
		await dialog.getByLabel(/Force maintenance while instances may still run/i).check();

		const confirm = dialog.getByRole('button', { name: 'Enter maintenance', exact: true });
		await expect(confirm).toBeDisabled();
		await expect(dialog.getByText('Enter a reason to continue.')).toBeVisible();
		await dialog.getByPlaceholder(/kernel upgrade/i).fill('kernel upgrade');
		await expect(confirm).toBeEnabled();
		await confirm.click();

		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({
			node_id: 'node-1',
			action: 'enter_maintenance',
			allow_workload_stop: false,
			force: true,
			reason: 'kernel upgrade'
		});
	});

	test('remove host requires reason and typed host ID and states supported stop behavior', async ({
		page
	}) => {
		await baseMocks(page);
		const mutations = await captureMutation(page, '**/v1/nodes/mutate', {
			accepted: true,
			task_id: 'task-node-3',
			node_id: 'node-1',
			summary: 'Removal accepted'
		});

		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01', exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Remove host' }).click();

		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Remove host hv-01 (node-1)?' })).toBeVisible();
		await expect(dialog.getByText(/tombstones the host identity, and revokes its certificate/i)).toBeVisible();
		await expect(dialog.getByText(/host ID cannot be reused/i).first()).toBeVisible();
		await expect(
			dialog.getByText(/legacy hosts\s+attempt a graceful stop and escalate to force-stop/i)
		).toBeVisible();
		await expect(dialog.getByText(/core-managed\s+hosts wait for graceful stops and never force-stop/i)).toBeVisible();
		await expect(dialog.getByText('Affected instances (2)')).toBeVisible();

		const confirm = dialog.getByRole('button', { name: 'Remove host', exact: true });
		await expect(confirm).toBeDisabled();
		await expect(dialog.getByText('Type the host ID (node-1) to confirm.')).toBeVisible();
		await dialog.getByPlaceholder(/hardware decommission/i).fill('hardware decommission');
		await dialog.getByPlaceholder('node-1').fill('node-1');
		await dialog.getByLabel(/Opt in to stopping affected instances before removal/i).check();
		await expect(confirm).toBeEnabled();
		await confirm.click();

		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({
			node_id: 'node-1',
			action: 'remove',
			allow_workload_stop: true,
			force: false,
			reason: 'hardware decommission'
		});
		await expect(page).toHaveURL(/\/nodes$/);
	});

	test('failed host removal keeps the dialog, selected action, and operator input open for retry', async ({
		page
	}) => {
		await baseMocks(page);
		let attempts = 0;
		await page.route('**/v1/nodes/mutate', async (route) => {
			attempts += 1;
			await route.fulfill({
				status: 409,
				contentType: 'application/json',
				body: JSON.stringify({ error: 'NODE_REMOVAL_REFUSED', message: 'removal refused' })
			});
		});

		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01', exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Remove host' }).click();

		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Remove host hv-01 (node-1)?' })).toBeVisible();
		const reason = dialog.getByPlaceholder(/hardware decommission/i);
		const nodeId = dialog.getByPlaceholder('node-1');
		const optIn = dialog.getByLabel(/Opt in to stopping affected instances before removal/i);
		await reason.fill('hardware decommission');
		await nodeId.fill('node-1');
		await optIn.check();
		const confirm = dialog.getByRole('button', { name: 'Remove host', exact: true });
		await expect(confirm).toBeEnabled();
		await confirm.click();

		await expect.poll(() => attempts).toBe(1);
		await expect(confirm).toBeEnabled();
		await expect(dialog).toBeVisible();
		await expect(dialog.getByRole('heading', { name: 'Remove host hv-01 (node-1)?' })).toBeVisible();
		await expect(reason).toHaveValue('hardware decommission');
		await expect(nodeId).toHaveValue('node-1');
		await expect(optIn).toBeChecked();
	});

	test('viewer role sees disabled host lifecycle controls with a visible reason', async ({
		page
	}) => {
		await loginAsRole(page, 'viewer');
		await baseMocks(page);
		await page.goto('/nodes/node-1');
		await expect(page.getByRole('heading', { name: 'hv-01', exact: true })).toBeVisible();
		await expect(page.getByText('Requires operator or admin role')).toBeVisible();
		await expect(page.getByRole('button', { name: /Drain host/ })).toBeDisabled();
		await expect(page.getByRole('button', { name: /Enter maintenance/ })).toBeDisabled();
		await expect(page.getByRole('button', { name: /Remove host/ })).toHaveCount(0);
	});

	test('VM detail More actions menu supports keyboard navigation, activation, Escape, and focus restoration', async ({
		page
	}) => {
		await baseMocks(page, { nodes: migrationNodes });
		await page.goto('/vms/vm-1');
		await waitForHydration(page);
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		const trigger = page.getByRole('button', { name: 'More actions' });
		await expect(trigger).toHaveAttribute('aria-haspopup', 'menu');
		await expect(trigger).not.toHaveAttribute('aria-controls');
		await expect(trigger).toHaveAttribute('aria-expanded', 'false');
		await trigger.focus();
		await page.keyboard.press('Enter');

		const menu = page.getByRole('menu', { name: 'More actions for web-server' });
		await expect(menu).toBeVisible();
		await expect(menu).toHaveAttribute('id', 'vm-detail-actions-menu');
		await expect(trigger).toHaveAttribute('aria-controls', 'vm-detail-actions-menu');
		await expect(trigger).toHaveAttribute('aria-expanded', 'true');
		const migrate = menu.getByRole('menuitem', { name: /Migrate/ });
		const nmi = menu.getByRole('menuitem', { name: /Inject NMI/ });
		const deleteItem = menu.getByRole('menuitem', { name: /Delete/ });
		await expect(menu.getByRole('menuitem', { name: /Rename/ })).toHaveCount(0);
		await expect(menu.getByRole('menuitem', { name: /Power Off/ })).toHaveCount(0);
		await expect(migrate).toBeFocused();

		await page.keyboard.press('ArrowDown');
		await expect(nmi).toBeFocused();
		await page.keyboard.press('ArrowDown');
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('ArrowUp');
		await expect(nmi).toBeFocused();
		await page.keyboard.press('ArrowUp');
		await expect(migrate).toBeFocused();
		await page.keyboard.press('End');
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('Home');
		await expect(migrate).toBeFocused();
		await page.keyboard.press('ArrowUp');
		await expect(deleteItem).toBeFocused();

		await page.keyboard.press('Escape');
		await expect(menu).toHaveCount(0);
		await expect(trigger).toBeFocused();
		await expect(trigger).toHaveAttribute('aria-expanded', 'false');
		await expect(trigger).not.toHaveAttribute('aria-controls');

		await page.keyboard.press('Enter');
		await expect(menu).toBeVisible();
		await expect(migrate).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(menu).toHaveCount(0);
		await expect(trigger).not.toBeFocused();
		await expect(
			page.getByRole('navigation', { name: 'Detail sections' }).getByRole('link', { name: 'Summary' })
		).toBeFocused();

		await trigger.focus();
		await page.keyboard.press('Enter');
		await expect(migrate).toBeFocused();
		await page.keyboard.press('Shift+Tab');
		await expect(menu).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Power Off' })).toBeFocused();

		await trigger.focus();
		await page.keyboard.press('Enter');
		await expect(migrate).toBeFocused();
		await page.keyboard.press('Enter');
		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Migrate instance' })).toBeVisible();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);
	});

	test('sidebar instance context menu supports keyboard navigation, activation, Escape, and focus restoration', async ({
		page
	}) => {
		await baseMocks(page);
		await page.goto('/vms');
		await waitForHydration(page);
		const trigger = page.getByRole('button', {
			name: 'Actions for instance web-server',
			exact: true
		});
		await expect(trigger).toHaveAttribute('aria-haspopup', 'menu');
		await expect(trigger).not.toHaveAttribute('aria-controls');
		await expect(trigger).toHaveAttribute('aria-expanded', 'false');
		await trigger.focus();
		await page.keyboard.press('Enter');

		const menu = page.getByRole('menu', { name: 'Actions for instance web-server' });
		await expect(menu).toBeVisible();
		await expect(menu).toHaveAttribute('id', 'instance-context-menu');
		await expect(trigger).toHaveAttribute('aria-controls', 'instance-context-menu');
		await expect(trigger).toHaveAttribute('aria-expanded', 'true');
		const open = menu.getByRole('menuitem', { name: 'Open' });
		const start = menu.getByRole('menuitem', { name: /Start/ });
		const deleteItem = menu.getByRole('menuitem', { name: /Delete/ });
		await expect(menu.getByRole('menuitem', { name: /Rename/ })).toHaveCount(0);
		await expect(open).toBeFocused();

		await page.keyboard.press('ArrowDown');
		await expect(menu.getByRole('menuitem', { name: 'Console' })).toBeFocused();
		await page.keyboard.press('ArrowDown');
		await expect(start).toBeFocused();
		await expect(start).toHaveAttribute('aria-disabled', 'true');
		await page.keyboard.press('Enter');
		await expect(menu).toBeVisible();
		await page.keyboard.press('End');
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('Home');
		await expect(open).toBeFocused();
		await page.keyboard.press('Escape');
		await expect(menu).toHaveCount(0);
		await expect(trigger).toBeFocused();
		await expect(trigger).toHaveAttribute('aria-expanded', 'false');
		await expect(trigger).not.toHaveAttribute('aria-controls');

		await page.keyboard.press('Enter');
		await expect(menu).toBeVisible();
		await expect(open).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(menu).toHaveCount(0);
		await expect(trigger).not.toBeFocused();
		await expect(
			page.locator('.app-nav__instance-row').nth(1).locator('a.app-nav__instance-link')
		).toBeFocused();

		await trigger.focus();
		await page.keyboard.press('Enter');
		await expect(menu).toBeVisible();
		await expect(open).toBeFocused();
		await page.keyboard.press('End');
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('Enter');
		const dialog = page.getByRole('dialog');
		await expect(
			dialog.getByRole('heading', { name: /Delete instance "web-server"/ })
		).toBeVisible();
	});

	test('migration deep link clears the query flag on cancel and does not reopen after reload', async ({
		page
	}) => {
		await baseMocks(page, { nodes: migrationNodes });
		await page.goto('/vms/vm-1?migrate=1');
		await waitForHydration(page);
		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Migrate instance' })).toBeVisible();
		await expect(page).toHaveURL(/migrate=1/);

		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);
		await expect(page).not.toHaveURL(/migrate=/);
		await expect(page).toHaveURL(/\/vms\/vm-1$/);

		await page.reload();
		await waitForHydration(page);
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		await expect(page.getByRole('dialog')).toHaveCount(0);
	});

	test('migration deep link clears the query flag on success and client-side history navigation does not reopen the modal', async ({
		page
	}) => {
		await baseMocks(page, { nodes: migrationNodes });
		const mutations = await captureMutation(page, '**/v1/vms/mutate', {
			accepted: true,
			task_id: 'task-migrate-url-1',
			vm_id: 'vm-1',
			summary: 'Migration accepted'
		});
		await page.goto('/vms');
		await waitForHydration(page);
		await page
			.getByRole('button', { name: 'Actions for instance web-server', exact: true })
			.click();
		const menu = page.getByRole('menu', { name: 'Actions for instance web-server' });
		await expect(menu).toBeVisible();
		await menu.getByRole('menuitem', { name: /Migrate/ }).click();
		await expect(page).toHaveURL(/\/vms\/vm-1\?migrate=1$/);
		const dialog = page.getByRole('dialog');
		await expect(dialog.getByRole('heading', { name: 'Migrate instance' })).toBeVisible();
		await dialog.locator('#migrate-target-node').selectOption('node-2');
		await dialog.getByRole('button', { name: 'Migrate instance' }).click();

		await expect.poll(() => mutations.length).toBe(1);
		await expect(dialog).toHaveCount(0);
		await expect(page).not.toHaveURL(/migrate=/);
		await expect(page).toHaveURL(/\/vms\/vm-1$/);

		// Both entries were created in the same document, so back/forward
		// exercise SvelteKit's popstate path rather than a full reload.
		await page.goBack();
		await expect(page).toHaveURL(/\/vms$/);
		await page.goForward();
		await expect(page).toHaveURL(/\/vms\/vm-1$/);
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		await expect(page.getByRole('dialog')).toHaveCount(0);

		await page.reload();
		await waitForHydration(page);
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		await expect(page.getByRole('dialog')).toHaveCount(0);
	});
});
