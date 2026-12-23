import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockImages,
	mockNodeDetail,
	mockNodes,
	mockOverview,
	mockVms,
	waitForHydration
} from './helpers';

const NETWORKS = {
	items: [
		{ network_id: 'net-1', name: 'default-net', scope: 'global', health: 'healthy', attached_vms: 1, exposure: 'private', policy: 'allow-all', last_task: 'created', alerts: 0, dhcp_enabled: true, ipam_mode: 'internal', is_default: true },
		{ network_id: 'net-2', name: 'app-net', scope: 'global', health: 'healthy', attached_vms: 0, exposure: 'private', policy: 'allow-all', last_task: 'created', alerts: 0, dhcp_enabled: true, ipam_mode: 'internal', is_default: false }
	],
	page: { page: 1, page_size: 50, total_items: 2 },
	filters: { applied: {} }
};

type HardwareSummary = {
	[ key: string ]: unknown;
	attached_nics: Array<Record<string, unknown>>;
};

function baseSummary(overrides: Record<string, unknown> = {}): HardwareSummary {
	const summary: HardwareSummary = {
		vm_id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		power_state: 'Stopped',
		desired_power_state: 'Stopped',
		observed_power_state: 'Stopped',
		power_state_source: 'observed',
		runtime_status: 'Stopped',
		explicit_observed_power_state: 'Stopped',
		health: 'healthy',
		cpu: '2',
		memory: '4.0 GiB',
		desired_generation: 7,
		attached_volumes: [],
		attached_nics: [],
		recent_tasks: [],
		snapshot_count: 0
	};
	return { ...summary, ...overrides } as HardwareSummary;
}

async function installBaseMocks(page: Page) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', NETWORKS);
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

function networkSection(page: Page) {
	return page.getByRole('heading', { name: 'Network' }).locator('xpath=ancestor::section[1]');
}

function networkName(networkId: string): string {
	return networkId === 'net-2' ? 'app-net' : 'default-net';
}

test.describe('VM Hardware Network section', () => {
	test.beforeEach(async ({ page }) => {
		await installBaseMocks(page);
	});

	test('stopped VM can add, change network with one replace, and remove a NIC', async ({ page }) => {
		const detail = { summary: baseSummary() };
		const calls: Array<{ kind: string; payload: Record<string, unknown> }> = [];

		await page.route('**/v1/vms/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
		});
		await page.route('**/v1/vms/nics/attach', async (route) => {
			const payload = route.request().postDataJSON() as Record<string, unknown>;
			calls.push({ kind: 'attach', payload });
			const networkId = String(payload.network_id);
			const nicId = `${payload.vm_id}-${networkId}`;
			detail.summary.attached_nics = [
				...(detail.summary.attached_nics as Array<Record<string, unknown>>),
				{
					nic_id: nicId,
					network_id: networkId,
					network_name: networkName(networkId),
					mac_address: typeof payload.mac_address === 'string' ? payload.mac_address : '02:00:00:00:00:22',
					ip_address: '10.0.0.22',
					nic_model: 'virtio',
					addressing_mode: 'internal'
				}
			];
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-attach-nic',
					vm_id: 'vm-1',
					attachment_id: nicId,
					nic_id: nicId,
					network_id: networkId,
					summary: 'Attaching network',
					next_refresh_path: '/v1/tasks/task-attach-nic'
				})
			});
		});
		await page.route('**/v1/vms/nics/replace', async (route) => {
			const payload = route.request().postDataJSON() as Record<string, unknown>;
			calls.push({ kind: 'replace', payload });
			const networkId = String(payload.network_id);
			detail.summary.attached_nics = (detail.summary.attached_nics as Array<Record<string, unknown>>).map(
				(nic) =>
					nic.nic_id === payload.attachment_id
						? { ...nic, network_id: networkId, network_name: networkName(networkId) }
						: nic
			);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-replace-nic',
					vm_id: 'vm-1',
					attachment_id: payload.attachment_id,
					nic_id: payload.attachment_id,
					network_id: networkId,
					summary: 'Replacing network attachment',
					next_refresh_path: '/v1/tasks/task-replace-nic'
				})
			});
		});
		await page.route('**/v1/vms/nics/detach', async (route) => {
			const payload = route.request().postDataJSON() as Record<string, unknown>;
			calls.push({ kind: 'detach', payload });
			detail.summary.attached_nics = (detail.summary.attached_nics as Array<Record<string, unknown>>).filter(
				(nic) => nic.nic_id !== payload.attachment_id
			);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: 'task-detach-nic',
					vm_id: 'vm-1',
					attachment_id: payload.attachment_id,
					nic_id: payload.attachment_id,
					network_id: null,
					summary: 'Detaching network',
					next_refresh_path: '/v1/tasks/task-detach-nic'
				})
			});
		});

		await gotoHardware(page);
		const section = networkSection(page);
		await expect(section.getByText('No networks are attached to this instance.')).toBeVisible();

		await section.getByTestId('network-add').click();
		const addDialog = page.getByRole('dialog', { name: 'Add NIC' });
		await expect(addDialog).toBeVisible();
		await addDialog.getByLabel('Network').selectOption('net-2');
		await addDialog.getByRole('button', { name: 'Add NIC' }).click();
		await expect(addDialog).toHaveCount(0);
		await expect(section.getByRole('link', { name: 'app-net' })).toHaveAttribute(
			'href',
			'/networks/net-2'
		);

		await section.getByTestId('network-replace-vm-1-net-2').click();
		const replaceDialog = page.getByRole('dialog', { name: 'Change network' });
		await expect(replaceDialog).toBeVisible();
		await expect(replaceDialog.getByLabel('Network')).toHaveValue('net-2');
		await replaceDialog.getByLabel('Network').selectOption('net-1');
		await replaceDialog.getByRole('button', { name: 'Save' }).click();
		await expect(replaceDialog).toHaveCount(0);
		await expect(section.getByRole('link', { name: 'default-net' })).toBeVisible();

		await section.getByTestId('network-remove-vm-1-net-2').click();
		const removeDialog = page.getByRole('dialog', { name: 'Remove NIC' });
		await expect(removeDialog).toBeVisible();
		await removeDialog.getByRole('button', { name: 'Remove NIC' }).click();
		await expect(removeDialog).toHaveCount(0);
		await expect(section.getByText('No networks are attached to this instance.')).toBeVisible();

		expect(calls).toEqual([
			{
				kind: 'attach',
				payload: { vm_id: 'vm-1', network_id: 'net-2', attachment_id: 'vm-1-net-2' }
			},
			{
				kind: 'replace',
				payload: { vm_id: 'vm-1', attachment_id: 'vm-1-net-2', network_id: 'net-1' }
			},
			{ kind: 'detach', payload: { vm_id: 'vm-1', attachment_id: 'vm-1-net-2' } }
		]);
	});

	test('running VM shows the truthful disabled reason and network actions are no-ops', async ({
		page
	}) => {
		const detail = {
			summary: baseSummary({
				power_state: 'Running',
				desired_power_state: 'Running',
				observed_power_state: 'Running',
				runtime_status: 'Running',
				explicit_observed_power_state: 'Running',
				attached_nics: [
					{
						nic_id: 'nic-a',
						network_id: 'net-1',
						network_name: 'default-net',
						mac_address: '02:00:00:00:00:01',
						ip_address: '10.0.0.5',
						nic_model: 'virtio',
						addressing_mode: 'internal'
					}
				]
			})
		};
		const calls: Array<Record<string, unknown>> = [];

		await page.route('**/v1/vms/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(detail)
			});
		});
		for (const endpoint of ['attach', 'replace', 'detach']) {
			await page.route(`**/v1/vms/nics/${endpoint}`, async (route) => {
				calls.push(route.request().postDataJSON() as Record<string, unknown>);
				await route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
			});
		}

		await gotoHardware(page);
		const section = networkSection(page);
		await expect(section.getByTestId('network-actions-disabled-reason')).toHaveText(
			'stop the VM to change network attachments'
		);
		const add = section.getByTestId('network-add');
		const replace = section.getByTestId('network-replace-nic-a');
		const remove = section.getByTestId('network-remove-nic-a');
		for (const button of [add, replace, remove]) {
			await expect(button).toHaveAttribute('aria-disabled', 'true');
			await button.click({ force: true });
		}
		await expect(page.getByRole('dialog')).toHaveCount(0);
		expect(calls).toEqual([]);
	});
});
