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

function computeSection(page: Page) {
	return page.getByRole('heading', { name: 'Compute' }).locator('xpath=ancestor::section[1]');
}

async function openEditDialog(page: Page) {
	await computeSection(page).getByRole('button', { name: 'Edit' }).click();
	const dialog = page.getByRole('dialog', { name: 'Edit compute' });
	await expect(dialog).toBeVisible();
	return dialog;
}

test.describe('VM Hardware tab', () => {
	test.beforeEach(async ({ page }) => {
		await installBaseMocks(page);
	});

	test('a stopped VM can resize both dimensions and shows the refreshed values', async ({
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
			const next = { ...detail.summary };
			if (typeof body.cpu_count === 'number') next.cpu = String(body.cpu_count);
			if (typeof body.memory_bytes === 'number') {
				next.memory = `${(body.memory_bytes / 1024 ** 3).toFixed(1)} GiB`;
			}
			if (typeof body.expected_generation === 'number') {
				next.desired_generation = body.expected_generation + 1;
			}
			detail.summary = next;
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
		const compute = computeSection(page);
		const edit = compute.getByRole('button', { name: 'Edit' });
		await expect(edit).toBeVisible();
		await expect(edit).not.toHaveAttribute('aria-disabled', 'true');
		await expect(compute.getByText('2', { exact: true })).toBeVisible();

		const dialog = await openEditDialog(page);
		await dialog.getByLabel('vCPU').fill('4');
		await dialog.getByLabel('Memory', { exact: true }).fill('8');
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

	test('blocks unchanged values, sends only CPU on change, and submits without expected_generation', async ({
		page
	}) => {
		const { desired_generation: _omitted, ...summaryWithoutGeneration } = baseSummary();
		const detail = { summary: summaryWithoutGeneration };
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
			const next = { ...detail.summary };
			if (typeof body.cpu_count === 'number') next.cpu = String(body.cpu_count);
			detail.summary = next;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-resize-cpu',
					vm_id: 'vm-1',
					summary: 'Resizing VM vm-1 to 4 vCPU'
				})
			});
		});

		await gotoHardware(page);
		const compute = computeSection(page);
		const dialog = await openEditDialog(page);
		await expect(dialog.getByLabel('vCPU')).toHaveValue('2');
		await expect(dialog.getByLabel('Memory', { exact: true })).toHaveValue('4');
		await expect(dialog.getByLabel('Memory unit')).toHaveValue('GiB');

		await dialog.getByRole('button', { name: 'Save' }).click();
		await expect(dialog.getByTestId('compute-edit-error')).toHaveText(
			'Enter a different vCPU or memory value.'
		);
		expect(payloads).toHaveLength(0);
		await expect(dialog).toBeVisible();

		await dialog.getByLabel('vCPU').fill('4');
		await dialog.getByRole('button', { name: 'Save' }).click();

		await expect.poll(() => payloads.length).toBe(1);
		expect(payloads[0]).toEqual({ vm_id: 'vm-1', cpu_count: 4 });
		expect(Object.keys(payloads[0])).toEqual(['vm_id', 'cpu_count']);
		await expect(dialog).toHaveCount(0);
		await expect(compute.getByText('4', { exact: true })).toBeVisible();
		await expect(compute.getByText('4.0 GiB')).toBeVisible();
	});

	test('sends only memory for a MiB-prefilled memory-only change without resubmitting CPU', async ({
		page
	}) => {
		const detail = { summary: baseSummary({ memory: '512.0 MiB' }) };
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
			const next = { ...detail.summary };
			if (typeof body.memory_bytes === 'number') {
				next.memory = `${(body.memory_bytes / 1024 ** 3).toFixed(1)} GiB`;
			}
			if (typeof body.expected_generation === 'number') {
				next.desired_generation = body.expected_generation + 1;
			}
			detail.summary = next;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-resize-mem',
					vm_id: 'vm-1',
					summary: 'Resizing VM vm-1 to 1 GiB memory'
				})
			});
		});

		await gotoHardware(page);
		const compute = computeSection(page);
		const dialog = await openEditDialog(page);
		await expect(dialog.getByLabel('Memory', { exact: true })).toHaveValue('512');
		await expect(dialog.getByLabel('Memory unit')).toHaveValue('MiB');

		await dialog.getByLabel('Memory unit').selectOption('GiB');
		await dialog.getByLabel('Memory', { exact: true }).fill('1');
		await dialog.getByRole('button', { name: 'Save' }).click();

		await expect.poll(() => payloads.length).toBe(1);
		expect(payloads[0]).toEqual({
			vm_id: 'vm-1',
			memory_bytes: 1024 ** 3,
			expected_generation: 7
		});
		expect(Object.keys(payloads[0])).toEqual(['vm_id', 'memory_bytes', 'expected_generation']);
		await expect(dialog).toHaveCount(0);
		await expect(compute.getByText('2', { exact: true })).toBeVisible();
		await expect(compute.getByText('1.0 GiB')).toBeVisible();
	});

	test('add disk creates then attaches in order and refreshes the Disks list', async ({ page }) => {
		const detail = { summary: { ...baseSummary(), attached_volumes: [] as unknown[] } };
		const calls: Array<{ kind: string; payload: Record<string, unknown> }> = [];
		let detailGets = 0;

		await page.route('**/v1/vms/get', async (route) => {
			detailGets += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
		});
		await page.route('**/v1/volumes/create', async (route) => {
			const body = route.request().postDataJSON() as Record<string, unknown>;
			calls.push({ kind: 'create', payload: body });
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-create-disk',
					volume_id: 'vol-added-1',
					summary: "Creating volume 'data-disk'",
					next_refresh_path: '/api/v1/tasks/task-create-disk'
				})
			});
		});
		await page.route('**/v1/volumes/mutate', async (route) => {
			const body = route.request().postDataJSON() as Record<string, unknown>;
			calls.push({ kind: 'mutate', payload: body });
			detail.summary.attached_volumes = [
				{
					volume_id: 'vol-added-1',
					name: 'data-disk',
					size: '20 GiB',
					device_name: 'vdb',
					read_only: false,
					health: 'healthy'
				}
			];
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-attach-disk',
					volume_id: 'vol-added-1',
					summary: 'Attaching volume vol-added-1'
				})
			});
		});

		await gotoHardware(page);
		const disks = page.getByRole('heading', { name: 'Disks' }).locator('xpath=ancestor::section[1]');
		await expect(disks.getByText('No disks are attached to this instance.')).toBeVisible();

		await disks.getByTestId('disk-add').click();
		const dialog = page.getByRole('dialog', { name: 'Add disk' });
		await expect(dialog).toBeVisible();
		const nodeInput = dialog.getByLabel(/Placement node/);
		await expect(nodeInput).toHaveValue('node-1');
		await expect(nodeInput).toHaveAttribute('readonly', '');
		await dialog.getByLabel(/Name/).fill('data-disk');
		await dialog.getByLabel(/Size \(GiB\)/).fill('20');
		await dialog.getByLabel(/Storage class/).selectOption('local');
		await dialog.getByRole('button', { name: 'Add disk' }).click();

		await expect.poll(() => calls.length).toBe(2);
		expect(calls).toEqual([
			{
				kind: 'create',
				payload: {
					name: 'data-disk',
					node_id: 'node-1',
					capacity_bytes: 20 * 1024 ** 3,
					storage_class: 'local'
				}
			},
			{
				kind: 'mutate',
				payload: {
					volume_id: 'vol-added-1',
					action: 'attach',
					force: false,
					vm_id: 'vm-1'
				}
			}
		]);
		await expect(dialog).toHaveCount(0);
		await expect(disks.getByRole('link', { name: 'data-disk', exact: true })).toHaveAttribute(
			'href',
			'/volumes/vol-added-1'
		);
		await expect(disks.getByText('20 GiB')).toBeVisible();
		expect(detailGets).toBeGreaterThanOrEqual(3);
		await expect(disks.getByTestId('disk-resize-reason')).toContainText(
			"standalone data volumes (volume kind is 'unknown')"
		);
		await expect(disks.getByTestId('disk-resize-guest-note')).toContainText(
			"expanding the guest filesystem is the operator's job"
		);
	});

	test('resizes a stopped attached local raw volume and states guest filesystem growth', async ({
		page
	}) => {
		const volume = {
			volume_id: 'vol-data',
			name: 'data-disk',
			size: '20.0 GiB',
			capacity_bytes: 20 * 1024 ** 3,
			device_name: 'vdb',
			read_only: false,
			health: 'healthy',
			desired_generation: 3,
			volume_kind: 'data',
			storage_class: 'local',
			image_type: 'raw',
			owner_id: 'u-admin',
			export_ref: ''
		};
		const detail = { summary: { ...baseSummary(), attached_volumes: [volume] } };
		const payloads: Array<Record<string, unknown>> = [];
		let detailGets = 0;

		await page.route('**/v1/vms/get', async (route) => {
			detailGets += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
		});
		await page.route('**/v1/volumes/mutate', async (route) => {
			const body = route.request().postDataJSON() as Record<string, unknown>;
			payloads.push(body);
			detail.summary.attached_volumes = [
				{
					...volume,
					size: '30.0 GiB',
					capacity_bytes: 30 * 1024 ** 3,
					desired_generation: 4
				}
			];
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-resize-disk',
					volume_id: 'vol-data',
					summary: 'Resizing volume data-disk'
				})
			});
		});

		await gotoHardware(page);
		const disks = page.getByRole('heading', { name: 'Disks' }).locator('xpath=ancestor::section[1]');
		const resize = disks.getByTestId('disk-resize-vol-data');
		await expect(resize).not.toHaveAttribute('aria-disabled', 'true');
		await expect(disks.getByTestId('disk-resize-reason')).toHaveCount(0);
		await expect(disks.getByTestId('disk-resize-guest-note')).toContainText(
			"expanding the guest filesystem is the operator's job"
		);

		await resize.click();
		const dialog = page.getByRole('dialog', { name: 'Resize disk' });
		await expect(dialog).toBeVisible();
		await expect(dialog.getByTestId('disk-resize-guest-note')).toContainText(
			"expanding the guest filesystem is the operator's job"
		);
		await dialog.getByLabel(/New size \(GiB\)/).fill('30');
		await dialog.getByRole('button', { name: 'Resize' }).click();

		await expect.poll(() => payloads.length).toBe(1);
		expect(payloads[0]).toEqual({
			volume_id: 'vol-data',
			action: 'resize',
			force: false,
			resize_bytes: 30 * 1024 ** 3,
			expected_generation: 3
		});
		await expect(dialog).toHaveCount(0);
		await expect(disks.getByText('30.0 GiB')).toBeVisible();
		expect(detailGets).toBeGreaterThanOrEqual(2);
	});

	test('disables attached disk resize for a running instance with a truthful reason', async ({
		page
	}) => {
		const detail = {
			summary: baseSummary({
				power_state: 'Running',
				desired_power_state: 'Running',
				observed_power_state: 'Running',
				attached_volumes: [
					{
						volume_id: 'vol-data',
						name: 'data-disk',
						size: '20.0 GiB',
						capacity_bytes: 20 * 1024 ** 3,
						device_name: 'vdb',
						read_only: false,
						health: 'healthy',
						desired_generation: 3,
						volume_kind: 'data',
						storage_class: 'local',
						image_type: 'raw',
						owner_id: 'u-admin',
						export_ref: ''
					}
				]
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
		const disks = page.getByRole('heading', { name: 'Disks' }).locator('xpath=ancestor::section[1]');
		const resize = disks.getByTestId('disk-resize-vol-data');
		await expect(resize).toHaveAttribute('aria-disabled', 'true');
		await expect(disks.getByTestId('disk-resize-reason')).toContainText(
			'Stop the instance before resizing an attached disk'
		);
		await resize.click({ force: true });
		await expect(page.getByRole('dialog')).toHaveCount(0);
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
		const compute = computeSection(page);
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
