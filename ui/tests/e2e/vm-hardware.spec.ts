import { test, expect, type Page } from '@playwright/test';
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

function baseSummary(overrides: Record<string, unknown> = {}) {
	return {
		vm_id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		power_state: 'Stopped',
		desired_power_state: 'Stopped',
		observed_power_state: 'Stopped',
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '2',
		memory: '4.0 GiB',
		desired_generation: 7,
		attached_volumes: [],
		attached_nics: [],
		recent_tasks: [],
		snapshot_count: 0,
		...overrides
	};
}

async function installBaseMocks(page: Page) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
	await mockApiResponse(page, '**/v1/tasks', {
		items: [],
		page: { page: 1, page_size: 50, total_items: 0 },
		filters: { applied: {} }
	});
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});
	await page.route('**/v1/monitoring/history', async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				schema_version: 1,
				target_kind: 'vm',
				target_id: 'vm-1',
				series: [],
				generated_at_ms: Date.now(),
				truncated: false
			})
		});
	});
}

async function gotoHardware(page: Page) {
	await page.goto('/vms/vm-1?tab=hardware');
	await waitForHydration(page);
	await expect(page.getByRole('heading', { name: 'Compute' })).toBeVisible();
}

test.describe('VM Hardware tab', () => {
	test.beforeEach(async ({ page }) => {
		await installBaseMocks(page);
	});

	test('a stopped VM can be resized from the Hardware tab and shows the refreshed values', async ({
		page
	}) => {
		const detail = { summary: baseSummary() };
		const payloads: Array<Record<string, unknown>> = [];

		await page.route('**/v1/vms/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
		});
		await page.route('**/v1/vms/resize', async (route) => {
			const body = route.request().postDataJSON() as Record<string, unknown>;
			payloads.push(body);
			detail.summary = {
				...detail.summary,
				cpu: String(body.cpu_count),
				memory: `${(Number(body.memory_bytes) / 1024 ** 3).toFixed(1)} GiB`,
				desired_generation: Number(body.expected_generation) + 1
			};
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-resize-1',
					vm_id: 'vm-1',
					summary: 'Resizing VM vm-1'
				})
			});
		});

		await gotoHardware(page);
		const compute = page
			.getByRole('heading', { name: 'Compute' })
			.locator('xpath=ancestor::section[1]');
		const edit = compute.getByRole('button', { name: 'Edit' });
		await expect(edit).toBeVisible();
		await expect(edit).not.toHaveAttribute('aria-disabled', 'true');
		await expect(compute.getByText('2', { exact: true })).toBeVisible();

		await edit.click();
		const dialog = page.getByRole('dialog', { name: 'Edit compute' });
		await expect(dialog).toBeVisible();
		await dialog.getByLabel('vCPU').fill('4');
		await dialog.getByLabel('Memory (GiB)').fill('8');
		await dialog.getByRole('button', { name: 'Save' }).click();

		await expect.poll(() => payloads.length).toBe(1);
		expect(payloads[0]).toEqual({
			vm_id: 'vm-1',
			cpu_count: 4,
			memory_bytes: 8 * 1024 ** 3,
			expected_generation: 7
		});
		expect(Object.keys(payloads[0])).toEqual([
			'vm_id',
			'cpu_count',
			'memory_bytes',
			'expected_generation'
		]);
		await expect(dialog).toHaveCount(0);
		await expect(compute.getByText('4', { exact: true })).toBeVisible();
		await expect(compute.getByText('8.0 GiB')).toBeVisible();
	});

	test('a running VM shows the disabled edit reason and cannot open the dialog', async ({
		page
	}) => {
		const detail = {
			summary: baseSummary({
				power_state: 'Running',
				desired_power_state: 'Running',
				observed_power_state: 'Running'
			})
		};
		await page.route('**/v1/vms/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
		});

		await gotoHardware(page);
		const compute = page
			.getByRole('heading', { name: 'Compute' })
			.locator('xpath=ancestor::section[1]');
		const edit = compute.getByRole('button', { name: 'Edit' });
		await expect(edit).toBeVisible();
		await expect(edit).toHaveAttribute('aria-disabled', 'true');
		await expect(edit).not.toHaveAttribute('disabled');
		await edit.focus();
		await expect(edit).toBeFocused();
		await expect(
			compute.getByText(
				'Live CPU/memory change is not supported; stop the instance first',
				{ exact: true }
			)
		).toBeVisible();

		// aria-disabled keeps the control focusable; Playwright's actionability
		// treats it as disabled, so force the click to prove the handler is a no-op.
		await edit.click({ force: true });
		await expect(page.getByRole('dialog')).toHaveCount(0);
	});
});
