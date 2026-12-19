import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockImages,
	mockNetworks,
	mockNodes,
	mockOverview,
	mockVms,
	navigateClientSide,
	waitForHydration
} from './helpers';

type StreamController = {
	pushTerminal: (task: Record<string, unknown>, options?: { duplicate?: boolean }) => void;
	pushEmpty: () => void;
	setTaskDetail: (detail: Record<string, unknown> | null) => void;
	setTaskGetFailure: (fail: boolean) => void;
	setInventoryFailure: (fail: boolean) => void;
};

async function setupOutcomeHarness(
	page: Page,
	createResponse: Record<string, unknown>,
	options: { failInventoryAfterCreate?: boolean } = {}
) {
	let failInventory = false;

	await page.route(/\/v1\/vms$/, async (route) => {
		if (route.request().method() === 'POST' && failInventory) {
			await route.fulfill({
				status: 503,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'inventory unavailable', code: 'UNAVAILABLE' })
			});
			return;
		}
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(mockVms)
		});
	});

	await page.route(/\/v1\/vms\/create$/, async (route) => {
		if (options.failInventoryAfterCreate) failInventory = true;
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(createResponse)
		});
	});

	await page.route(/\/v1\/vms\/delete$/, async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				accepted: true,
				task_id: 'task-delete-1',
				vm_id: 'vm-1',
				summary: "Deleting VM 'web-server'",
				next_refresh_path: '/api/v1/tasks/task-delete-1'
			})
		});
	});

	await page.route(/\/v1\/tasks$/, async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				items: [],
				page: { page: 1, page_size: 50, total_items: 0 },
				filters: { applied: {} }
			})
		});
	});

	let taskDetail: Record<string, unknown> | null = null;
	let failTaskGet = false;
	await page.route(/\/v1\/tasks\/get$/, async (route) => {
		if (failTaskGet) {
			await route.fulfill({
				status: 503,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'task lookup unavailable', code: 'UNAVAILABLE' })
			});
			return;
		}
		if (!taskDetail) {
			await route.fulfill({
				status: 404,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'task not found', code: 'NOT_FOUND' })
			});
			return;
		}
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({ detail: taskDetail })
		});
	});

	let releaseStream!: (body: string) => void;
	const streamBody = new Promise<string>((resolve) => {
		releaseStream = resolve;
	});
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		const body = await streamBody;
		await route.fulfill({
			status: 200,
			headers: {
				'content-type': 'text/event-stream',
				'cache-control': 'no-cache'
			},
			body
		});
	});

	await mockApiResponse(page, /\/v1\/nodes$/, mockNodes);
	await mockApiResponse(page, /\/v1\/images$/, mockImages);
	await mockApiResponse(page, /\/v1\/networks$/, mockNetworks);
	await mockApiResponse(page, /\/v1\/overview$/, mockOverview);

	const controller: StreamController = {
		pushTerminal(task, options) {
			const event = `data: ${JSON.stringify({ items: [task] })}\n\n`;
			releaseStream(options?.duplicate ? `${event}${event}` : event);
		},
		pushEmpty() {
			releaseStream(': keepalive\n\n');
		},
		setTaskDetail(detail) {
			taskDetail = detail;
		},
		setTaskGetFailure(fail) {
			failTaskGet = fail;
		},
		setInventoryFailure(fail) {
			failInventory = fail;
		}
	};
	return controller;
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

test.describe('Accepted vs terminal operation outcomes', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
	});

	test('pending create shows its operation reference, then confirms terminal success and survives route change', async ({ page }) => {
		const stream = await setupOutcomeHarness(page, {
			accepted: true,
			task_id: 'task-create-ok',
			vm_id: 'vm-new-ok',
			summary: "Creating VM 'demo-ok'",
			next_refresh_path: '/api/v1/tasks/task-create-ok'
		});

		await page.goto('/vms');
		await waitForHydration(page);
		await submitCreateVm(page, 'demo-ok');

		const notice = page.getByTestId('operation-outcome');
		await expect(notice).toHaveAttribute('data-phase', 'accepted-running');
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-ok');
		await expect(notice).toContainText(/pending/i);
		await expect(notice).toContainText(/not running/i);
		await expect(page.getByText(/created successfully/i)).toHaveCount(0);
		await expect(
			page.getByRole('dialog').getByRole('button', { name: 'Create instance', exact: true })
		).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Close', exact: true })).toBeVisible();
		await expect(page.getByTestId('operation-link')).toHaveAttribute('href', '/tasks/task-create-ok');
		await expect(page.getByTestId('operation-link')).toContainText('View task task-create-ok');

		const toastAction = page.getByTestId('toast-action').first();
		await expect(toastAction).toHaveAttribute('href', '/tasks/task-create-ok');
		await expect(toastAction).toHaveAttribute('aria-label', /task-create-ok/);

		stream.pushTerminal(
			{
				task_id: 'task-create-ok',
				status: 'Succeeded',
				summary: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-new-ok',
				event_unix_ms: Date.now()
			},
			{ duplicate: true }
		);

		await expect(notice).toHaveAttribute('data-phase', 'terminal-success');
		await expect(notice).toContainText(/Completed/i);
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-ok');
		await expect(page.locator('.toast--success')).toContainText(/Completed: Create instance for demo-ok/i);

		// Repeated terminal SSE delivery must not create a second terminal
		// notification.
		await page.waitForTimeout(300);
		await expect(page.locator('.toast--success')).toHaveCount(1);

		// Terminal confirmation remains visible after a client-side route change.
		await navigateClientSide(page, '/tasks');
		await expect(page.locator('.toast--success')).toContainText('task-create-ok');
		await expect(page.locator('.toast--success').getByTestId('toast-action')).toHaveAttribute(
			'href',
			'/tasks/task-create-ok'
		);
	});

	test('pending create surfaces a terminal failure with recorded cause, target and operation reference', async ({ page }) => {
		const stream = await setupOutcomeHarness(page, {
			accepted: true,
			task_id: 'task-create-fail',
			vm_id: 'vm-new-fail',
			summary: "Creating VM 'demo-fail'",
			next_refresh_path: '/api/v1/tasks/task-create-fail'
		});

		await page.goto('/vms');
		await waitForHydration(page);
		await submitCreateVm(page, 'demo-fail');

		const notice = page.getByTestId('operation-outcome');
		await expect(notice).toHaveAttribute('data-phase', 'accepted-running');
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-fail');

		stream.pushTerminal({
			task_id: 'task-create-fail',
			status: 'Failed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-new-fail',
			error_code: 'AGENT_REJECTED',
			error_message: 'vm.sock refused boot',
			event_unix_ms: Date.now()
		});

		await expect(notice).toHaveAttribute('data-phase', 'terminal-failure');
		await expect(notice).toContainText(/Failed/i);
		await expect(notice).toContainText('demo-fail');
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-fail');
		await expect(page.getByTestId('operation-error-code')).toHaveText('AGENT_REJECTED');
		await expect(page.getByTestId('operation-error-message')).toHaveText('vm.sock refused boot');
		await expect(page.locator('.toast--success')).toHaveCount(0);
		await expect(page.getByText(/created successfully/i)).toHaveCount(0);
	});

	test('accepted create with failed refresh reports refresh-unknown and keeps reconciliation context', async ({ page }) => {
		const stream = await setupOutcomeHarness(
			page,
			{
				accepted: true,
				task_id: 'task-create-refresh',
				vm_id: 'vm-new-refresh',
				summary: "Creating VM 'demo-refresh'",
				next_refresh_path: '/api/v1/tasks/task-create-refresh'
			},
			{ failInventoryAfterCreate: true }
		);

		await page.goto('/vms');
		await waitForHydration(page);
		await submitCreateVm(page, 'demo-refresh');

		const notice = page.getByTestId('operation-outcome');
		await expect(notice).toHaveAttribute('data-phase', 'refresh-unknown');
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-refresh');
		await expect(notice).toContainText(/State refresh failed after task task-create-refresh/i);
		await expect(notice).toContainText(/inventory unavailable/i);
		await expect(notice).toContainText(/reconcile before retrying/i);
		await expect(page.getByTestId('operation-link')).toHaveAttribute(
			'href',
			'/tasks/task-create-refresh'
		);
		await expect(page.locator('.toast--error')).toContainText(/reconcile before retrying/i);
		await expect(page.locator('.toast--success')).toHaveCount(0);
		await expect(page.getByText(/created successfully/i)).toHaveCount(0);

		// Reconciliation failure must be surfaced without discarding the
		// retained operation reference/context.
		stream.setTaskGetFailure(true);
		await page.getByTestId('operation-reconcile').click();
		await expect(page.getByTestId('operation-reconcile-error')).toContainText(
			/task lookup unavailable/i
		);
		await expect(notice).toHaveAttribute('data-phase', 'refresh-unknown');
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-refresh');

		// Authoritative task evidence from the GET endpoint resolves the
		// unknown state to terminal success.
		stream.setTaskGetFailure(false);
		stream.setInventoryFailure(false);
		stream.setTaskDetail({
			task_id: 'task-create-refresh',
			status: 'Succeeded',
			operation: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-new-refresh',
			actor: 'webui',
			started_unix_ms: Date.now() - 1000,
			finished_unix_ms: Date.now()
		});
		await page.getByTestId('operation-reconcile').click();
		await expect(notice).toHaveAttribute('data-phase', 'terminal-success');
		await expect(notice).toContainText(/Completed/i);
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-refresh');
		await expect(page.locator('.toast--success')).toContainText(/task-create-refresh/i);
		await expect(page.getByTestId('operation-reconcile-error')).toHaveCount(0);
		await expect(page.getByTestId('operation-refresh-error')).toHaveCount(0);
		await expect(page.locator('.toast--error')).toHaveCount(0);

		stream.pushEmpty();
	});

	test('terminal confirmation with failed state refresh offers retry refresh and clears stale view when it recovers', async ({ page }) => {
		const stream = await setupOutcomeHarness(page, {
			accepted: true,
			task_id: 'task-create-stale-refresh',
			vm_id: 'vm-new-stale-refresh',
			summary: "Creating VM 'demo-stale-refresh'",
			next_refresh_path: '/api/v1/tasks/task-create-stale-refresh'
		});

		await page.goto('/vms');
		await waitForHydration(page);
		await submitCreateVm(page, 'demo-stale-refresh');

		const notice = page.getByTestId('operation-outcome');
		await expect(notice).toHaveAttribute('data-phase', 'accepted-running');
		stream.setInventoryFailure(true);
		stream.pushTerminal({
			task_id: 'task-create-stale-refresh',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-new-stale-refresh',
			event_unix_ms: Date.now()
		});

		await expect(notice).toHaveAttribute('data-phase', 'terminal-success');
		await expect(notice).toContainText(/Completed/i);
		await expect(page.getByTestId('operation-refresh-error')).toContainText(/inventory unavailable/i);
		await expect(page.getByTestId('operation-refresh-error')).toContainText(/retry the state refresh/i);
		await expect(page.getByTestId('operation-refresh')).toBeVisible();
		await expect(page.getByTestId('operation-reconcile')).toHaveCount(0);
		await expect(page.locator('.toast--error')).toContainText(/inventory unavailable/i);

		stream.setInventoryFailure(false);
		await page.getByTestId('operation-refresh').click();
		await expect(page.getByTestId('operation-refresh-error')).toHaveCount(0);
		await expect(page.getByTestId('operation-refresh')).toHaveCount(0);
		await expect(page.locator('.toast--error')).toHaveCount(0);
		await expect(notice).toHaveAttribute('data-phase', 'terminal-success');
	});

	test('accepted delete never claims the instance is deleted and retains the operation reference', async ({ page }) => {
		const stream = await setupOutcomeHarness(page, {
			accepted: true,
			task_id: 'unused-create',
			vm_id: 'unused',
			summary: ''
		});

		await page.goto('/vms');
		await waitForHydration(page);
		await page.getByRole('button', { name: 'Actions for instance web-server', exact: true }).click();
		await page.getByRole('menuitem', { name: 'Delete', exact: true }).click();
		await page.getByLabel('Type instance name to confirm deletion').fill('web-server');
		await page.getByRole('button', { name: 'Delete instance web-server' }).click();

		const toast = page.locator('.toast--info');
		await expect(toast).toContainText(/Delete instance accepted for web-server/i);
		await expect(toast).toContainText('task-delete-1');
		await expect(toast).not.toContainText(/deleted/i);
		await expect(toast.getByTestId('toast-action')).toHaveAttribute(
			'href',
			'/tasks/task-delete-1'
		);
		await expect(toast.getByTestId('toast-action')).toHaveAttribute('aria-label', /task-delete-1/);

		stream.pushEmpty();
	});
});
