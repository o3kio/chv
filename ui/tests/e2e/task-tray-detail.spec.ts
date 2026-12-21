import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockImages,
	mockNetworks,
	mockNodes,
	mockOverview,
	mockVms,
	navigateClientSide,
	waitForHydration
} from './helpers';

const STARTED = 1_700_000_000_000;
const FINISHED = STARTED + 5_000;

const LONG_MESSAGE = [
	'marker-diagnostic-start',
	...Array.from(
		{ length: 110 },
		(_, index) => `step ${index + 1}: applying network rule ${index + 1} on instance web-server`
	),
	'password=hunter2-should-not-render',
	'Authorization: Bearer super-secret-token',
	'PATH=/usr/local/sbin:/usr/local/bin:/usr/bin',
	'HOME=/root',
	'CHV_SESSION_TOKEN=session-secret-value',
	'marker-diagnostic-end'
].join('\n');

const RELATED_EVENTS = Array.from({ length: 12 }, (_, index) => ({
	event_id: `evt-${index + 1}`,
	type: 'task.progress',
	severity: 'info',
	message:
		index === 0
			? 'event zero password=event-secret-should-not-render'
			: `event ${index} observed on target web-server`,
	occurred_unix_ms: STARTED + index * 100
}));

const FAILED_TASK = {
	task_id: 'task-failed-long',
	status: 'Failed',
	operation: 'StartVM',
	resource_kind: 'vm',
	resource_id: 'vm-1',
	resource_name: 'web-server',
	actor: 'ops-admin',
	started_unix_ms: STARTED,
	finished_unix_ms: FINISHED,
	failure_summary: 'vm.sock refused boot',
	error_code: 'AGENT_REJECTED',
	error_message: LONG_MESSAGE,
	related_events: RELATED_EVENTS,
	// Uncatalogued authorization/environment fields must never be rendered.
	authorization: 'Bearer hidden-field-token',
	environment: { PATH: '/usr/bin', CHV_SECRET: 'hidden-environment-secret' }
};

const ACTIVE_TASK = {
	task_id: 'task-accepted-1',
	status: 'Queued',
	operation: 'Create instance',
	resource_kind: 'vm',
	resource_id: 'vm-2',
	resource_name: 'db-server',
	actor: 'ops-admin',
	started_unix_ms: STARTED + 6_000
};

const VM_DETAIL = {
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
		snapshot_count: 0,
		recent_tasks: [
			{
				task_id: FAILED_TASK.task_id,
				status: 'Failed',
				summary: 'StartVM',
				operation: 'vm start',
				started_unix_ms: STARTED,
				error_code: 'AGENT_REJECTED',
				error_message: 'vm.sock refused boot'
			}
		]
	}
};

type DetailBehavior = 'ok' | 'forbidden' | 'not_found' | 'unavailable';

async function json(route: import('@playwright/test').Route, status: number, body: unknown) {
	await route.fulfill({
		status,
		contentType: 'application/json',
		body: JSON.stringify(body)
	});
}

async function installTaskDetailMocks(page: Page) {
	await loginAsAdmin(page);
	await page.route(/\/v1\/overview$/, (route) => json(route, 200, mockOverview));
	await page.route(/\/v1\/nodes$/, (route) => json(route, 200, mockNodes));
	await page.route(/\/v1\/vms$/, (route) => json(route, 200, mockVms));
	await page.route(/\/v1\/vms\/get$/, (route) => json(route, 200, VM_DETAIL));
	await page.route(/\/v1\/images$/, (route) => json(route, 200, mockImages));
	await page.route(/\/v1\/networks$/, (route) => json(route, 200, mockNetworks));
	await page.route(/\/v1\/tasks$/, async (route) => {
		const request = route.request().postDataJSON() as {
			page_size?: number;
			filters?: Record<string, string>;
		};
		const pageSize = request.page_size ?? 200;
		const filters = request.filters ?? {};
		const allTasks = [ACTIVE_TASK, FAILED_TASK];
		const items =
			filters.window === 'active'
				? [ACTIVE_TASK]
				: filters.status
					? allTasks.filter((item) => item.status === filters.status)
					: allTasks;
		await json(route, 200, {
			items,
			page: { page: 1, page_size: pageSize, total_items: items.length },
			filters: { applied: filters }
		});
	});
	await page.route(/\/v1\/tasks\/stream/, (route) => route.fulfill({ status: 204, body: '' }));

	let behavior: DetailBehavior = 'ok';
	await page.route(/\/v1\/tasks\/get$/, async (route) => {
		if (behavior === 'forbidden') {
			await json(route, 403, {
				message: 'forbidden: secret policy text',
				code: 'FORBIDDEN'
			});
			return;
		}
		if (behavior === 'not_found') {
			await json(route, 404, { message: 'task not found', code: 'NOT_FOUND' });
			return;
		}
		if (behavior === 'unavailable') {
			await json(route, 503, {
				message: 'password=upstream-secret unavailable',
				code: 'UNAVAILABLE'
			});
			return;
		}
		const request = route.request().postDataJSON() as { task_id?: string };
		if (request.task_id === FAILED_TASK.task_id) {
			await json(route, 200, { detail: FAILED_TASK });
			return;
		}
		if (request.task_id === ACTIVE_TASK.task_id) {
			await json(route, 200, { detail: ACTIVE_TASK });
			return;
		}
		await json(route, 404, { message: 'task not found', code: 'NOT_FOUND' });
	});

	return {
		setDetailBehavior(next: DetailBehavior) {
			behavior = next;
		}
	};
}

async function submitCreateVm(page: Page, name: string) {
	await page.getByRole('button', { name: /create instance/i }).click();
	const dialog = page.getByRole('dialog');
	await expect(page.locator('#vm-name')).toBeVisible();
	await page.locator('#vm-name').fill(name);
	await dialog.getByRole('button', { name: 'Next', exact: true }).click();
	await expect(page.locator('#vm-username')).toBeVisible();
	await dialog.getByRole('button', { name: 'Next', exact: true }).click();
	await expect(page.getByText('Review configuration')).toBeVisible();
	await dialog.getByRole('button', { name: 'Create instance', exact: true }).click();
}

test.describe('Task tray and canonical task detail (#1126)', () => {
	test('task links open the canonical deep link with full copyable diagnostic, events paging, and target links', async ({
		page,
		context
	}) => {
		await context.grantPermissions(['clipboard-read', 'clipboard-write']);
		await installTaskDetailMocks(page);

		await page.goto('/tasks');
		await waitForHydration(page);

		const failedLink = page.getByTestId('failed-task-link');
		await expect(failedLink).toHaveAttribute('href', '/tasks/task-failed-long');
		await page
			.locator('[data-testid="task-row-link"]', { hasText: 'StartVM' })
			.first()
			.waitFor();
		await expect(
			page.locator('[data-testid="task-row-link"]', { hasText: 'StartVM' }).first()
		).toHaveAttribute('href', '/tasks/task-failed-long');
		await failedLink.click();

		await expect(page).toHaveURL('/tasks/task-failed-long');
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute('data-state', 'ready');
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-long');
		await expect(page.getByTestId('task-detail-operation-value')).toHaveText('StartVM');
		await expect(page.getByTestId('task-detail-target')).toContainText('web-server');
		await expect(page.getByTestId('task-detail-target').getByRole('link')).toHaveAttribute(
			'href',
			'/vms/vm-1'
		);
		await expect(page.getByTestId('task-detail-actor')).toHaveText('ops-admin');
		await expect(page.getByTestId('task-detail-started')).toContainText(
			/(UTC|GMT|[A-Z]{2,5})/
		);
		await expect(page.getByTestId('task-detail-duration')).toHaveText('5s');
		await expect(page.getByTestId('task-detail-error-code')).toHaveText('AGENT_REJECTED');

		const message = page.getByTestId('task-detail-error-message');
		await expect(message).toContainText('marker-diagnostic-start');
		await expect(message).toContainText('marker-diagnostic-end');
		const messageText = await message.innerText();
		expect(messageText.length).toBeGreaterThan(2_000);
		for (const secret of [
			'hunter2-should-not-render',
			'super-secret-token',
			'/usr/local/sbin',
			'HOME=/root',
			'session-secret-value',
			'hidden-field-token',
			'hidden-environment-secret'
		]) {
			expect(messageText).not.toContain(secret);
			expect(await page.locator('body').innerText()).not.toContain(secret);
		}

		// Opening the tray surfaces the recent failure with the same redaction
		// contract as the detail route, and Escape restores focus to its toggle.
		const trayToggle = page.getByTestId('task-tray-toggle');
		await trayToggle.focus();
		await page.keyboard.press('Enter');
		const trayFailure = page
			.getByTestId('task-tray-failure-item')
			.filter({ hasText: 'task-failed-long' });
		await expect(trayFailure).toContainText('AGENT_REJECTED');
		await expect(trayFailure).toContainText('marker-diagnostic-start');
		const trayFailureText = await trayFailure.innerText();
		for (const secret of ['hunter2-should-not-render', 'super-secret-token', 'session-secret-value']) {
			expect(trayFailureText).not.toContain(secret);
		}
		await page.keyboard.press('Escape');
		await expect(page.getByTestId('task-tray-panel')).toBeHidden();
		expect(await trayToggle.evaluate((el) => el === document.activeElement)).toBe(true);

		// The full message is selectable and copyable.
		const selectedText = await message.evaluate((el) => {
			const range = document.createRange();
			range.selectNodeContents(el);
			const selection = window.getSelection();
			selection?.removeAllRanges();
			selection?.addRange(range);
			return selection?.toString() ?? '';
		});
		expect(selectedText).toContain('marker-diagnostic-start');
		expect(selectedText).toContain('marker-diagnostic-end');
		await page.getByTestId('copy-task-message').click();
		await expect(page.getByTestId('copy-task-message')).toHaveText('Copied');
		const clipboardText = await page.evaluate(() => navigator.clipboard.readText());
		expect(clipboardText).toContain('marker-diagnostic-start');
		expect(clipboardText).toContain('marker-diagnostic-end');

		// Related events are supplied by this fixture and paginated/bounded.
		await expect(page.getByTestId('task-related-events-page')).toContainText('Page 1 of 3');
		await expect(page.getByTestId('task-related-event')).toHaveCount(5);
		await expect(page.getByTestId('task-related-events')).not.toContainText(
			'event-secret-should-not-render'
		);
		await expect(page.getByTestId('task-related-event').first()).toContainText('event zero');
		await page.getByTestId('task-related-events-next').click();
		await expect(page.getByTestId('task-related-events-page')).toContainText('Page 2 of 3');
		await expect(page.getByTestId('task-related-event').first()).toContainText('event 5');
		await page.getByTestId('task-related-events-next').click();
		await expect(page.getByTestId('task-related-events-page')).toContainText('Page 3 of 3');
		await expect(page.getByTestId('task-related-event')).toHaveCount(2);

		// Target link reaches the instance, whose timeline links back to the
		// canonical task detail route.
		await page.getByTestId('task-detail-target').getByRole('link').click();
		await expect(page).toHaveURL('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		const timelineLink = page.getByTestId('task-timeline-link');
		await expect(timelineLink).toHaveAttribute('href', '/tasks/task-failed-long');
		await timelineLink.click();
		await expect(page).toHaveURL('/tasks/task-failed-long');
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-long');
	});

	test('hard loads and legacy operations redirects resolve the same task or explicit error state', async ({
		page
	}) => {
		const detail = await installTaskDetailMocks(page);

		await page.goto('/tasks/task-failed-long');
		await waitForHydration(page);
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute('data-state', 'ready');
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-long');

		await page.goto('/operations/task-failed-long');
		await expect(page).toHaveURL('/tasks/task-failed-long');
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-long');

		await page.goto('/operations');
		await expect(page).toHaveURL('/tasks');

		detail.setDetailBehavior('forbidden');
		await page.goto('/tasks/task-failed-long');
		await waitForHydration(page);
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute('data-state', 'forbidden');
		await expect(page.getByTestId('task-detail-forbidden')).toContainText(
			'Task access forbidden'
		);
		await expect(page.locator('body')).not.toContainText('secret policy text');

		detail.setDetailBehavior('not_found');
		await page.goto('/tasks/task-missing');
		await waitForHydration(page);
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute('data-state', 'not_found');
		await expect(page.getByTestId('task-detail-not_found')).toContainText('Task not found');

		detail.setDetailBehavior('unavailable');
		await page.goto('/tasks/task-failed-long');
		await waitForHydration(page);
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute(
			'data-state',
			'unavailable'
		);
		await expect(page.getByTestId('task-detail-unavailable')).toContainText(
			'Task details unavailable'
		);
		await expect(page.locator('body')).not.toContainText('upstream-secret');
		await expect(page.getByTestId('task-detail-retry')).toHaveText('Retry loading details');

		detail.setDetailBehavior('ok');
		await page.getByTestId('task-detail-retry').click();
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-long');
	});

	test('accepted operations remain discoverable in the tray across navigation, collapse/reopen, and refresh', async ({
		page
	}) => {
		await loginAsAdmin(page);
		await page.route(/\/v1\/overview$/, (route) => json(route, 200, mockOverview));
		await page.route(/\/v1\/nodes$/, (route) => json(route, 200, mockNodes));
		await page.route(/\/v1\/vms$/, async (route) => {
			if (route.request().method() === 'POST') {
				await json(route, 200, mockVms);
				return;
			}
			await json(route, 200, mockVms);
		});
		await page.route(/\/v1\/vms\/create$/, (route) =>
			json(route, 200, {
				accepted: true,
				task_id: 'task-accepted-live',
				vm_id: 'vm-new-live',
				summary: "Creating VM 'demo-tray'",
				next_refresh_path: '/api/v1/tasks/task-accepted-live'
			})
		);
		await page.route(/\/v1\/images$/, (route) => json(route, 200, mockImages));
		await page.route(/\/v1\/networks$/, (route) => json(route, 200, mockNetworks));
		await page.route(/\/v1\/tasks\/stream/, (route) => route.fulfill({ status: 204, body: '' }));

		let listItems: Record<string, unknown>[] = [];
		await page.route(/\/v1\/tasks$/, async (route) => {
			const request = route.request().postDataJSON() as {
				page_size?: number;
				filters?: Record<string, string>;
			};
			const pageSize = request.page_size ?? 200;
			const filters = request.filters ?? {};
			const items =
				filters.window === 'active'
					? listItems.filter((item) => item.status === 'Queued' || item.status === 'Running')
					: filters.status
						? listItems.filter((item) => item.status === filters.status)
						: listItems;
			await json(route, 200, {
				items,
				page: {
					page: 1,
					page_size: pageSize,
					total_items: items.length,
					total_pages: items.length > 0 ? 1 : 0
				},
				filters: { applied: filters }
			});
		});

		await page.goto('/vms');
		await waitForHydration(page);
		await submitCreateVm(page, 'demo-tray');

		await expect(page.getByTestId('operation-outcome')).toHaveAttribute(
			'data-phase',
			'accepted-running'
		);
		await page.getByRole('dialog').getByRole('button', { name: 'Close', exact: true }).click();
		await expect(page.getByRole('dialog')).toHaveCount(0);
		await expect(page.getByTestId('task-tray-active-count')).toHaveText('1 active');

		const toggle = page.getByTestId('task-tray-toggle');
		const panel = page.getByTestId('task-tray-panel');
		await expect(toggle).toHaveAttribute('aria-expanded', 'false');
		await toggle.focus();
		await page.keyboard.press('Enter');
		await expect(toggle).toHaveAttribute('aria-expanded', 'true');
		await expect(panel).toBeVisible();
		expect(await toggle.evaluate((el) => el === document.activeElement)).toBe(true);

		const activeItem = page
			.getByTestId('task-tray-active-item')
			.filter({ hasText: 'task-accepted-live' });
		await expect(activeItem).toBeVisible();
		await expect(activeItem.getByTestId('task-tray-task-link')).toHaveAttribute(
			'href',
			'/tasks/task-accepted-live'
		);
		await expect(activeItem).toContainText('Accepted');
		await expect(panel.locator('[aria-live]')).toHaveCount(0);
		const progress = activeItem.getByTestId('task-tray-indeterminate');
		await expect(progress).toHaveAttribute('role', 'progressbar');
		expect(await progress.getAttribute('aria-valuenow')).toBeNull();

		// Navigating elsewhere keeps the accepted operation visible.
		await navigateClientSide(page, '/tasks');
		await expect(page).toHaveURL('/tasks');
		await expect(
			page.getByTestId('task-tray-active-item').filter({ hasText: 'task-accepted-live' })
		).toBeVisible();

		// Escape closes the tray and restores focus to its toggle without a
		// persistent focus steal.
		await toggle.focus();
		await page.keyboard.press('Escape');
		await expect(toggle).toHaveAttribute('aria-expanded', 'false');
		await expect(panel).toBeHidden();
		expect(await toggle.evaluate((el) => el === document.activeElement)).toBe(true);
		expect(await page.evaluate(() => localStorage.getItem('chv-task-tray-collapsed'))).toBe('1');

		await page.keyboard.press('Enter');
		await expect(page.getByTestId('task-tray-panel')).toBeVisible();

		// A hard refresh re-authorizes through /v1/tasks; the accepted task is
		// still discoverable and the user's open preference persists.
		listItems = [{ ...ACTIVE_TASK, task_id: 'task-accepted-live' }];
		await page.reload();
		await waitForHydration(page);
		await expect(page.getByTestId('task-tray-toggle')).toHaveAttribute(
			'aria-expanded',
			'true'
		);
		await expect(
			page.getByTestId('task-tray-active-item').filter({ hasText: 'task-accepted-live' })
		).toBeVisible();

		await page.getByTestId('task-tray-toggle').focus();
		await page.keyboard.press('Escape');
		await expect(page.getByTestId('task-tray-toggle')).toHaveAttribute(
			'aria-expanded',
			'false'
		);
		await page.reload();
		await waitForHydration(page);
		await expect(page.getByTestId('task-tray-toggle')).toHaveAttribute(
			'aria-expanded',
			'false'
		);
		await expect(page.getByTestId('task-tray-active-count')).toHaveText('1 active');
		await page.getByTestId('task-tray-toggle').focus();
		await page.keyboard.press('Enter');
		await expect(
			page
				.getByTestId('task-tray-active-item')
				.filter({ hasText: 'task-accepted-live' })
				.getByTestId('task-tray-task-link')
		).toHaveAttribute('href', '/tasks/task-accepted-live');
	});

	test('keeps an older active task visible across more than 100 newer completed tasks with truthful totals', async ({
		page
	}) => {
		await loginAsAdmin(page);
		await page.route(/\/v1\/overview$/, (route) => json(route, 200, mockOverview));
		await page.route(/\/v1\/nodes$/, (route) => json(route, 200, mockNodes));
		await page.route(/\/v1\/vms$/, (route) => json(route, 200, mockVms));
		await page.route(/\/v1\/images$/, (route) => json(route, 200, mockImages));
		await page.route(/\/v1\/networks$/, (route) => json(route, 200, mockNetworks));
		await page.route(/\/v1\/tasks\/stream/, (route) => route.fulfill({ status: 204, body: '' }));

		const completed = Array.from({ length: 150 }, (_, index) => ({
			...ACTIVE_TASK,
			task_id: `completed-${index}`,
			status: 'Succeeded',
			operation: 'CreateVm',
			started_unix_ms: STARTED + index * 1000
		}));
		const olderActive = {
			...ACTIVE_TASK,
			task_id: 'older-active',
			status: 'Running',
			operation: 'StartVM',
			started_unix_ms: STARTED
		};
		const failures = Array.from({ length: 7 }, (_, index) => ({
			...FAILED_TASK,
			task_id: `failed-${index}`,
			finished_unix_ms: FINISHED + index * 100
		}));
		const requests: Array<{ filters?: Record<string, string>; page_size?: number }> = [];
		await page.route(/\/v1\/tasks$/, async (route) => {
			const request = route.request().postDataJSON() as {
				page_size?: number;
				filters?: Record<string, string>;
			};
			requests.push(request);
			const filters = request.filters ?? {};
			const pageSize = request.page_size ?? 200;
			let items: Record<string, unknown>[];
			let total: number;
			if (filters.window === 'active') {
				items = [olderActive];
				total = 1;
			} else if (filters.status === 'Failed') {
				items = failures;
				total = failures.length;
			} else if (filters.status) {
				items = [];
				total = 0;
			} else {
				// If the tray ever falls back to a single unfiltered page, the older
				// active task is hidden behind these 150 newer completed rows.
				items = completed;
				total = completed.length;
			}
			await json(route, 200, {
				items,
				page: { page: 1, page_size: pageSize, total_items: total },
				filters: { applied: filters }
			});
		});

		await page.goto('/vms');
		await waitForHydration(page);
		const toggle = page.getByTestId('task-tray-toggle');
		await expect(toggle).toBeVisible();
		await toggle.click();
		const panel = page.getByTestId('task-tray-panel');
		await expect(panel).toBeVisible();
		await expect(panel.getByText('Active tasks')).toBeVisible();
		await expect(
			page.getByTestId('task-tray-active-item').filter({ hasText: 'older-active' })
		).toBeVisible();
		await expect(page.getByTestId('task-tray-active-total')).toHaveText('1');
		await expect(page.getByTestId('task-tray-failure-total')).toHaveText('7');
		await expect(panel).toContainText('Showing 5 of 7 recent failures.');
		const failureStatuses = ['Failed', 'Rejected', 'Conflict', 'Stale'];
		expect(requests.length).toBeGreaterThanOrEqual(1 + failureStatuses.length);
		expect(requests.some((request) => request.filters?.window === 'active')).toBe(true);
		for (const status of failureStatuses) {
			expect(requests.some((request) => request.filters?.status === status)).toBe(true);
		}
		expect(
			requests.every(
				(request) =>
					request.page_size === 200 &&
					(request.filters?.window === 'active' ||
						typeof request.filters?.status === 'string' &&
						failureStatuses.includes(request.filters.status))
			)
		).toBe(true);
	});

	test('detail and open tray reflow at narrow widths without unsupported actions or fabricated completion', async ({
		page
	}) => {
		await installTaskDetailMocks(page);

		for (const width of [390, 640]) {
			await page.setViewportSize({ width, height: 844 });
			await page.goto('/tasks/task-accepted-1');
			await waitForHydration(page);
			await expect(page.getByTestId('task-detail-progress')).toBeVisible();
			const bar = page.getByTestId('task-detail-progress').getByRole('progressbar');
			expect(await bar.getAttribute('aria-valuenow')).toBeNull();
			expect(await bar.getAttribute('aria-valuetext')).toBeTruthy();
			await expect(page.getByRole('button', { name: /cancel/i })).toHaveCount(0);
			await expect(page.getByRole('button', { name: /retry/i })).toHaveCount(0);

			const overflowWithoutTray = await page.evaluate(
				() => document.documentElement.scrollWidth - document.documentElement.clientWidth
			);
			expect(overflowWithoutTray).toBeLessThanOrEqual(0);

			const toggle = page.getByTestId('task-tray-toggle');
			await toggle.focus();
			await page.keyboard.press('Enter');
			await expect(page.getByTestId('task-tray-panel')).toBeVisible();
			await expect(page.getByTestId('task-tray-panel-update-status')).toContainText(
				/Updated|Refreshing|Refresh unavailable/
			);
			await expect(page.getByTestId('task-tray-update-status-text')).toContainText(
				/Updated|Refreshing|Refresh unavailable/
			);
			await expect(page.getByTestId('task-tray-update-status')).not.toHaveCSS(
				'background-color',
				'rgba(0, 0, 0, 0)'
			);
			const trayBox = await page.getByTestId('task-tray').boundingBox();
			expect(trayBox).not.toBeNull();
			expect(trayBox!.x).toBeGreaterThanOrEqual(0);
			expect(trayBox!.x + trayBox!.width).toBeLessThanOrEqual(width + 0.5);
			const overflowWithTray = await page.evaluate(
				() => document.documentElement.scrollWidth - document.documentElement.clientWidth
			);
			expect(overflowWithTray).toBeLessThanOrEqual(0);

			await page.keyboard.press('Escape');
			await expect(page.getByTestId('task-tray-toggle')).toHaveAttribute(
				'aria-expanded',
				'false'
			);
		}

		await page.setViewportSize({ width: 390, height: 844 });
		await page.goto('/tasks/task-failed-long');
		await waitForHydration(page);
		await expect(page.getByTestId('task-detail-error-message')).toContainText(
			'marker-diagnostic-end'
		);
		const overflowOnFailedDetail = await page.evaluate(
			() => document.documentElement.scrollWidth - document.documentElement.clientWidth
		);
		expect(overflowOnFailedDetail).toBeLessThanOrEqual(0);
	});
});
