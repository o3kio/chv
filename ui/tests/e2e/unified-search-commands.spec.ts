import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	waitForHydration,
	mockOverview,
	mockNodes,
	mockVms,
	mockNodeDetail,
	mockImages,
	mockNetworks
} from './helpers';

const mockVolumes = {
	items: [
		{
			volume_id: 'vol-1',
			name: 'root',
			node_id: 'node-1',
			health: 'healthy',
			size: '10 GB',
			attached_vm_id: 'vm-1',
			attached_vm_name: 'web-server',
			status: 'ready',
			last_task: 'created',
			alerts: 0,
			policy: 'local'
		}
	],
	page: { page: 1, page_size: 50, total_items: 1 },
	filters: { applied: {} }
};

const mockVmDetail = {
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
		recent_tasks: [],
		attached_volumes: [],
		attached_nics: [],
		snapshot_count: 0
	}
};

async function loginWithRole(page: Page, role: 'admin' | 'viewer') {
	await page.context().addCookies([
		{ name: 'chv_logged_in', value: '1', domain: 'localhost', path: '/', sameSite: 'Strict' },
		{ name: 'chv_role', value: role, domain: 'localhost', path: '/', sameSite: 'Strict' }
	]);
}

async function installBaseMocks(page: Page, role: 'admin' | 'viewer' = 'admin') {
	if (role === 'admin') {
		await loginAsAdmin(page);
	} else {
		await loginWithRole(page, role);
	}
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/vms/get', mockVmDetail);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await mockApiResponse(page, '**/v1/volumes', mockVolumes);
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});
}

async function gotoReady(page: Page, path: string) {
	await page.goto(path);
	await waitForHydration(page);
}

function paletteDialog(page: Page) {
	return page.getByRole('dialog', { name: 'Command palette' });
}

async function openPaletteFromTrigger(page: Page) {
	const trigger = page.getByRole('button', { name: /search commands or jump to a resource/i });
	await trigger.click();
	await expect(paletteDialog(page)).toBeVisible();
	return trigger;
}

async function runPaletteCommand(page: Page, query: string) {
	await openPaletteFromTrigger(page);
	const palette = paletteDialog(page);
	const input = palette.getByRole('textbox', { name: 'Command search' });
	await input.fill(query);
	const options = palette.getByRole('option');
	await expect(options).toHaveCount(1);
	await expect(options.first()).toContainText(query, { ignoreCase: true });
	await page.keyboard.press('Enter');
	await expect(palette).toHaveCount(0);
}

test.describe('Unified search and commands', () => {
	test('Ctrl+K, Meta+K, and the top bar open exactly one palette and restore focus', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const trigger = page.getByRole('button', {
			name: /search commands or jump to a resource/i
		});
		const palette = paletteDialog(page);

		await trigger.focus();
		await page.keyboard.press('Control+k');
		await expect(palette).toHaveCount(1);
		await expect(palette).toBeVisible();
		await expect(palette.getByRole('textbox', { name: 'Command search' })).toBeFocused();
		await page.keyboard.press('Escape');
		await expect(palette).toHaveCount(0);
		await expect(trigger).toBeFocused();

		// Meta+K is accepted on every platform, not only macOS.
		await page.keyboard.press('Meta+k');
		await expect(palette).toHaveCount(1);
		await expect(palette.getByRole('textbox', { name: 'Command search' })).toBeFocused();
		await page.keyboard.press('Escape');
		await expect(palette).toHaveCount(0);
		await expect(trigger).toBeFocused();

		await trigger.click();
		await expect(palette).toHaveCount(1);
		await expect(palette).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(palette).toHaveCount(0);
		await expect(trigger).toBeFocused();
	});

	test('searches loaded instances and hosts by name or ID with metadata and synonyms', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const trigger = await openPaletteFromTrigger(page);
		const palette = paletteDialog(page);
		await expect(palette.getByTestId('search-coverage')).toContainText(/loaded inventory/i);
		await expect(palette.getByTestId('search-coverage')).toContainText(
			/1 host, 2 instances/
		);

		const input = palette.getByRole('textbox', { name: 'Command search' });
		await input.fill('web-server');
		const options = palette.getByRole('option');
		await expect(options).toHaveCount(1);
		await expect(options.first()).toContainText('web-server');
		await expect(options.first()).toContainText('Instance');
		await expect(options.first()).toContainText('ID: vm-1');
		await expect(options.first()).toContainText('Host hv-01 (node-1)');

		await input.fill('vm-1');
		await expect(options.first()).toContainText('web-server');
		await expect(options.first()).toContainText('ID: vm-1');

		await input.fill('hv-01');
		await expect(options.first()).toContainText('hv-01');
		await expect(options.first()).toContainText('Host');
		await expect(options.first()).toContainText('ID: node-1');

		await input.fill('node-1');
		await expect(options.first()).toContainText('hv-01');
		await expect(options.first()).toContainText('Host');
		await expect(options.first()).toContainText('ID: node-1');

		// Familiar operator synonyms continue to find pages and resources.
		await input.fill('vm');
		await expect(palette.getByRole('option', { name: /Instances/ }).first()).toBeVisible();
		await expect(palette.getByRole('option', { name: /web-server/ })).toBeVisible();

		await input.fill('node');
		await expect(palette.getByRole('option', { name: /Hosts/ }).first()).toBeVisible();
		await expect(palette.getByRole('option', { name: /hv-01/ })).toBeVisible();

		// Selecting the loaded host navigates to its detail route and closes the palette.
		await input.fill('node-1');
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/nodes/node-1');
		await expect(palette).toHaveCount(0);
		await expect(trigger).toBeFocused();
	});

	test('create and import commands open real forms without submitting mutations', async ({
		page
	}) => {
		const mutationRequests: string[] = [];
		page.on('request', (request) => {
			if (
				request.method() === 'POST' &&
				/\/(vms\/create|networks\/create|volumes\/create|images\/import)(\?.*)?$/.test(
					request.url()
				)
			) {
				mutationRequests.push(request.url());
			}
		});

		await installBaseMocks(page);
		await gotoReady(page, '/');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		await runPaletteCommand(page, 'Create instance');
		await expect(page).toHaveURL('/vms');
		await expect(page.getByRole('dialog', { name: /Create instance — Step 1 of 3/ })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		await runPaletteCommand(page, 'Create network');
		await expect(page).toHaveURL('/networks');
		await expect(page.getByRole('dialog', { name: 'Create network' })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		await runPaletteCommand(page, 'Create volume');
		await expect(page).toHaveURL('/volumes');
		await expect(page.getByRole('dialog', { name: 'Create volume' })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		await runPaletteCommand(page, 'Import image');
		await expect(page).toHaveURL('/images');
		await expect(page.getByRole('dialog', { name: 'Import image' })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		// A normal list visit does not reopen a create/import form.
		await gotoReady(page, '/networks');
		await expect(page).toHaveURL('/networks');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		expect(mutationRequests).toEqual([]);
	});

	test('labels loaded-inventory coverage, exposes full inventory, and never fetches unauthorized resources', async ({
		page
	}) => {
		await loginWithRole(page, 'viewer');
		const restrictedNodes = {
			...mockNodes,
			items: [mockNodes.items[0]],
			page: { page: 1, page_size: 100, total_items: 1 }
		};
		const restrictedVms = {
			...mockVms,
			items: [mockVms.items[0]],
			page: { page: 1, page_size: 100, total_items: 1 }
		};
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/nodes', restrictedNodes);
		await mockApiResponse(page, '**/v1/vms', restrictedVms);
		await page.route(/\/v1\/tasks\/stream/, async (route) => {
			await route.fulfill({ status: 204, body: '' });
		});
		const unauthorizedRequests: string[] = [];
		for (const path of ['/v1/images', '/v1/networks', '/v1/volumes']) {
			await page.route(`**${path}`, async (route) => {
				unauthorizedRequests.push(path);
				await route.fulfill({
					status: 403,
					contentType: 'application/json',
					body: JSON.stringify({ error: 'forbidden' })
				});
			});
		}

		await gotoReady(page, '/');
		await openPaletteFromTrigger(page);
		const palette = paletteDialog(page);
		const coverage = palette.getByTestId('search-coverage');
		await expect(coverage).toContainText(/loaded inventory/i);
		await expect(coverage).toContainText(/1 host, 1 instance/);
		await expect(coverage.getByRole('button', { name: 'Hosts' })).toBeVisible();
		await expect(coverage.getByRole('button', { name: 'Instances' })).toBeVisible();

		const input = palette.getByRole('textbox', { name: 'Command search' });
		await input.fill('web-server');
		await expect(palette.getByRole('option', { name: /web-server/ })).toBeVisible();
		await expect(unauthorizedRequests).toEqual([]);

		// The viewer's restricted fixture does not contain db-server; search
		// must not invent it or fetch another resource catalog to find it.
		await input.fill('db-server');
		await expect(palette.getByText(/No results found for "db-server"/)).toBeVisible();
		await expect(unauthorizedRequests).toEqual([]);

		// Full-inventory escape hatch navigates to the authorized Hosts list.
		await coverage.getByRole('button', { name: 'Hosts' }).click();
		await expect(page).toHaveURL('/nodes');
		await expect(palette).toHaveCount(0);
		expect(unauthorizedRequests).toEqual([]);
	});

	test('bounds recent results and clears them on logout', async ({ page }) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		await runPaletteCommand(page, 'Go to Hosts');
		await expect(page).toHaveURL('/nodes');

		await openPaletteFromTrigger(page);
		const palette = paletteDialog(page);
		await expect(palette.getByText('Recent', { exact: true })).toBeVisible();
		await expect(palette.getByRole('option', { name: /Go to Hosts/ })).toBeVisible();

		const storedBeforeLogout = await page.evaluate(() => {
			const raw = localStorage.getItem('chv-recent-searches');
			return raw ? JSON.parse(raw) : [];
		});
		expect(storedBeforeLogout.length).toBe(1);
		expect(storedBeforeLogout[0].name).toBe('Go to Hosts');
		expect(JSON.stringify(storedBeforeLogout)).not.toContain('token');
		expect(JSON.stringify(storedBeforeLogout)).not.toContain('password');

		// Clear recent is a bounded, explicit UI action and leaves no stored items.
		await palette.getByRole('button', { name: 'Clear recent' }).click();
		await expect(palette.getByText('Recent', { exact: true })).toHaveCount(0);
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();
		await page.keyboard.press('Escape');

		// Add another recent, then sign out; account-scoped state is cleared.
		await runPaletteCommand(page, 'Go to Hosts');
		await openPaletteFromTrigger(page);
		await expect(palette.getByRole('option', { name: /Go to Hosts/ })).toBeVisible();
		await page.keyboard.press('Escape');
		await page.getByRole('button', { name: /sign out/i }).click();
		await expect(page).toHaveURL('/login');
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();
		expect(await page.evaluate(() => localStorage.getItem('chv-api-token'))).toBeNull();

		// A stale recent seeded for a previous account is removed on the public
		// login route before any new account can see it.
		await page.evaluate(() => {
			localStorage.setItem(
				'chv-recent-searches',
				JSON.stringify([
					{
						id: 'vm-1',
						type: 'vm',
						name: 'previous-tenant-vm',
						route: '/vms/vm-1',
						resourceId: 'vm-1'
					}
				])
			);
		});
		await page.reload();
		await waitForHydration(page);
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();
	});
});
