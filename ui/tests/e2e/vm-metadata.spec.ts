import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockImages,
	mockNetworks,
	mockNodeDetail,
	mockNodes,
	mockOverview,
	waitForHydration
} from './helpers';

interface FixtureVm {
	vm_id: string;
	name: string;
	node_id: string;
	power_state: string;
	desired_power_state: string;
	observed_power_state: string;
	power_state_source: string;
	health: string;
	cpu: string;
	memory: string;
	desired_generation: number;
	attached_volumes: unknown[];
	attached_nics: unknown[];
	recent_tasks: unknown[];
	snapshot_count: number;
	description: string | null;
	labels: Record<string, string>;
}

function makeVm(overrides: Partial<FixtureVm> = {}): FixtureVm {
	return {
		vm_id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		power_state: 'Running',
		desired_power_state: 'Running',
		observed_power_state: 'Running',
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '2',
		memory: '4.0 GiB',
		desired_generation: 7,
		attached_volumes: [],
		attached_nics: [],
		recent_tasks: [],
		snapshot_count: 0,
		description: 'Initial note',
		labels: { env: 'prod' },
		...overrides
	};
}

function listItem(vm: FixtureVm, index = 0) {
	return {
		...vm,
		volume_count: 0,
		nic_count: 0,
		last_task: '',
		alerts: 0,
		...(index > 0 ? {} : {})
	};
}

async function installMocks(
	page: Page,
	vm: FixtureVm,
	handler: (body: Record<string, unknown>, vm: FixtureVm) => Promise<{ status: number; body: unknown }>,
	payloads: Array<Record<string, unknown>>,
	listPayloads: Array<Record<string, unknown>> = []
) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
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
	await page.route('**/v1/vms/get', async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({ summary: { ...vm } })
		});
	});
	await page.route('**/v1/vms', async (route) => {
		const body = route.request().postDataJSON() as Record<string, unknown>;
		listPayloads.push(body);
		const filters = (body.filters ?? {}) as Record<string, string>;
		const matchesLabel =
			!filters.label ||
			Object.entries(vm.labels).some(
				([key, value]) =>
					key === filters.label || `${key}=${value}` === filters.label || value === filters.label
			);
		const items = matchesLabel ? [listItem(vm)] : [];
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				items,
				page: { page: 1, page_size: 50, total_items: items.length },
				filters: { applied: filters }
			})
		});
	});
	await page.route('**/v1/vms/metadata', async (route) => {
		const body = route.request().postDataJSON() as Record<string, unknown>;
		payloads.push(body);
		const result = await handler(body, vm);
		await route.fulfill({
			status: result.status,
			contentType: 'application/json',
			body: JSON.stringify(result.body)
		});
	});
}

function applyMetadata(body: Record<string, unknown>, vm: FixtureVm) {
	if (typeof body.name === 'string') vm.name = body.name;
	if (body.description !== undefined) vm.description = body.description as string | null;
	if (body.labels !== undefined) vm.labels = (body.labels as Record<string, string> | null) ?? {};
	if (typeof body.expected_generation === 'number') {
		vm.desired_generation = body.expected_generation + 1;
	} else {
		vm.desired_generation += 1;
	}
}

function acceptedResponse(body: Record<string, unknown>) {
	return {
		status: 200,
		body: {
			accepted: true,
			task_id: `task-metadata-${String(body.name ?? 'edit')}`,
			vm_id: 'vm-1',
			summary: "Updating VM 'vm-1' metadata",
			next_refresh_path: '/api/v1/tasks/task-metadata'
		}
	};
}

test.describe('VM metadata operations', () => {
	test('inline rename shows pending state and refreshes detail, tree and inventory without reload', async ({
		page
	}) => {
		const vm = makeVm();
		const payloads: Array<Record<string, unknown>> = [];
		await installMocks(page, vm, async (body, current) => {
			await new Promise((resolve) => setTimeout(resolve, 250));
			if (
				typeof body.expected_generation === 'number' &&
				body.expected_generation !== current.desired_generation
			) {
				return {
					status: 409,
					body: { message: 'stale generation for vm vm-1', code: 'CONFLICT' }
				};
			}
			applyMetadata(body, current);
			return acceptedResponse(body);
		}, payloads);

		await page.goto('/vms/vm-1?tab=summary');
		await waitForHydration(page);
		await expect(page.getByRole('heading', { level: 1, name: 'web-server' })).toBeVisible();
		const navRow = page.locator('[data-testid="nav-instance-row"][data-vm-id="vm-1"]');
		await expect(navRow).toContainText('web-server');

		await page.evaluate(() => {
			(window as unknown as { __metadataMarker?: string }).__metadataMarker = 'kept';
		});
		await page.getByRole('button', { name: 'Rename instance' }).click();
		const input = page.getByLabel('Instance display name');
		await input.fill('renamed-vm');
		await page.getByRole('button', { name: 'Save' }).click();

		await expect.poll(() => payloads.length).toBe(1);
		await expect(input).toBeDisabled();
		const save = page.getByRole('button', { name: 'Save' });
		await expect(save).toHaveAttribute('aria-busy', 'true');
		expect(payloads[0]).toEqual({
			vm_id: 'vm-1',
			name: 'renamed-vm',
			expected_generation: 7
		});

		await expect(page.getByRole('heading', { level: 1, name: 'renamed-vm' })).toBeVisible();
		await expect(navRow).toContainText('renamed-vm');
		expect(
			await page.evaluate(
				() => (window as unknown as { __metadataMarker?: string }).__metadataMarker
			)
		).toBe('kept');

		await page.locator('a[href="/vms"]').first().click();
		await expect(page).toHaveURL(/\/vms$/);
		await expect(page.getByRole('link', { name: 'renamed-vm', exact: true })).toBeVisible();
		expect(
			await page.evaluate(
				() => (window as unknown as { __metadataMarker?: string }).__metadataMarker
			)
		).toBe('kept');
	});

	test('description and labels editor updates summary metadata after refresh', async ({ page }) => {
		const vm = makeVm();
		const payloads: Array<Record<string, unknown>> = [];
		await installMocks(page, vm, async (body, current) => {
			applyMetadata(body, current);
			return acceptedResponse(body);
		}, payloads);

		await page.goto('/vms/vm-1?tab=summary');
		await waitForHydration(page);
		await page.getByRole('button', { name: 'Edit metadata' }).click();
		const dialog = page.getByRole('dialog', { name: 'Edit metadata' });
		await expect(dialog).toBeVisible();
		await dialog.getByLabel('Description').fill('Primary web frontend');
		await dialog.getByRole('button', { name: 'Add label' }).click();
		await dialog.getByLabel('Label key 2').fill('tier');
		await dialog.getByLabel('Label value 2').fill('web');
		await dialog.getByRole('button', { name: 'Save' }).click();

		await expect.poll(() => payloads.length).toBe(1);
		expect(payloads[0]).toEqual({
			vm_id: 'vm-1',
			description: 'Primary web frontend',
			labels: { env: 'prod', tier: 'web' },
			expected_generation: 7
		});
		await expect(dialog).toHaveCount(0);
		const summary = page.getByRole('heading', { name: 'Instance summary' }).locator('xpath=ancestor::section[1]');
		await expect(summary.getByText('Primary web frontend')).toBeVisible();
		await expect(summary.getByText('env=prod, tier=web')).toBeVisible();
	});

	test('shows local validation errors and retains server CAS rejection inline', async ({ page }) => {
		const vm = makeVm();
		const payloads: Array<Record<string, unknown>> = [];
		await installMocks(page, vm, async (body) => ({
			status: 409,
			body: {
				message: `stale generation for vm vm-1: expected ${String(body.expected_generation)}, current 8`,
				code: 'CONFLICT'
			}
		}), payloads);

		await page.goto('/vms/vm-1?tab=summary');
		await waitForHydration(page);
		await page.getByRole('button', { name: 'Edit metadata' }).click();
		const dialog = page.getByRole('dialog', { name: 'Edit metadata' });
		await dialog.getByRole('button', { name: 'Save' }).click();
		await expect(dialog.getByTestId('metadata-edit-error')).toContainText(
			'No metadata changes to save.'
		);
		expect(payloads).toHaveLength(0);

		await dialog.getByRole('button', { name: 'Add label' }).click();
		await dialog.getByLabel('Label key 2').fill('bad key');
		await dialog.getByLabel('Label value 2').fill('x');
		await dialog.getByLabel('Description').fill('Changed');
		await dialog.getByRole('button', { name: 'Save' }).click();
		await expect(dialog.getByTestId('metadata-edit-error')).toContainText('Label key');
		expect(payloads).toHaveLength(0);

		await dialog.getByLabel('Label key 2').fill('tier');
		await dialog.getByRole('button', { name: 'Save' }).click();
		await expect.poll(() => payloads.length).toBe(1);
		await expect(dialog.getByTestId('metadata-edit-error')).toContainText('stale generation');
		await expect(dialog).toBeVisible();
	});

	test('sends the label filter to the inventory list request', async ({ page }) => {
		const vm = makeVm();
		const payloads: Array<Record<string, unknown>> = [];
		const listPayloads: Array<Record<string, unknown>> = [];
		await installMocks(page, vm, async (body, current) => {
			applyMetadata(body, current);
			return acceptedResponse(body);
		}, payloads, listPayloads);

		await page.goto('/vms?label=env%3Dprod');
		await waitForHydration(page);
		await expect(page.getByRole('link', { name: 'web-server', exact: true })).toBeVisible();
		expect(listPayloads.some((body) => (body.filters as Record<string, string>).label === 'env=prod')).toBe(
			true
		);
	});
});
