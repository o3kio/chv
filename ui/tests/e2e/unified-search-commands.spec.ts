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
	await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/vms/get', mockVmDetail);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await mockApiResponse(page, '**/v1/volumes', mockVolumes);
	await mockApiResponse(page, '**/v1/tasks', {
		items: [],
		page: { page: 1, page_size: 200, total_items: 0 },
		filters: { applied: {} }
	});
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});
	await page.route('**/v1/auth/logout', async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});
	await mockApiResponse(page, '**/v1/monitoring/health', {
		schema_version: 1,
		available: true,
		degraded_reason: null,
		last_ingest_at_ms: null,
		last_maintenance_at_ms: null,
		accepted_batches: 0,
		duplicate_batches: 0,
		rejected_batches: 0,
		unavailable_batches: 0,
		headroom_bytes: null,
		headroom_probe_failed: false,
		raw_samples: 0,
		generated_at_ms: 0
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

	test('accepts operator synonyms for UUID-keyed hosts and instances and ignores punctuation-only queries', async ({
		page
	}) => {
		const nodeId = '3f1c2d4e-5a6b-4c7d-8e9f-0a1b2c3d4e5f';
		const vmId = '9b8a7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d';
		await loginWithRole(page, 'admin');
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
		await mockApiResponse(page, '**/v1/nodes', {
			...mockNodes,
			items: [{ ...mockNodes.items[0], node_id: nodeId, name: 'rack-a' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		await mockApiResponse(page, '**/v1/vms', {
			...mockVms,
			items: [
				{
					...mockVms.items[0],
					vm_id: vmId,
					name: 'web-server',
					node_id: nodeId
				}
			],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		await page.route(/\/v1\/tasks\/stream/, async (route) => {
			await route.fulfill({ status: 204, body: '' });
		});
		await gotoReady(page, '/');

		await openPaletteFromTrigger(page);
		const palette = paletteDialog(page);
		const input = palette.getByRole('textbox', { name: 'Command search' });

		const vmOption = palette.getByRole('option', {
			name: /^web-server Instance ID: 9b8a7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d/
		});
		const hostOption = palette.getByRole('option', {
			name: /^rack-a Host ID: 3f1c2d4e-5a6b-4c7d-8e9f-0a1b2c3d4e5f/
		});
		for (const query of ['vm', 'vms', 'instance', 'instances', 'virtual machine']) {
			await input.fill(query);
			await expect(vmOption).toBeVisible();
		}
		for (const query of ['node', 'nodes', 'host', 'hosts', 'server', 'machine', 'hypervisor']) {
			await input.fill(query);
			await expect(hostOption).toBeVisible();
		}

		for (const punctuation of ['---', '!!!', '@']) {
			await input.fill(punctuation);
			await expect(palette.getByRole('option')).toHaveCount(0);
			await expect(palette.getByText(`No results found for "${punctuation}"`)).toBeVisible();
		}
	});

	test('create and import commands open real forms without submitting mutations', async ({
		page
	}) => {
		// BFF list/get reads are POST requests; allow only those known read-only
		// paths and fail on any other mutating request (create/import/mutate/etc.).
		const readOnlyPostPaths = new Set([
			'/v1/overview',
			'/v1/monitoring/alerts',
			'/v1/nodes',
			'/v1/nodes/get',
			'/v1/vms',
			'/v1/vms/get',
			'/v1/images',
			'/v1/networks',
			'/v1/volumes',
			'/v1/tasks'
		]);
		const readRequests: string[] = [];
		const mutationRequests: string[] = [];
		page.on('request', (request) => {
			const method = request.method().toUpperCase();
			if (method === 'GET' || method === 'HEAD' || method === 'OPTIONS') return;
			const path = new URL(request.url()).pathname;
			if (readOnlyPostPaths.has(path)) {
				readRequests.push(`${method} ${path}`);
			} else {
				mutationRequests.push(`${method} ${path}`);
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
		expect(readRequests).toContain('POST /v1/monitoring/alerts');
		expect(mutationRequests).not.toContain('POST /v1/monitoring/alerts');
	});

	test('opening a create form from a filtered list preserves the list filters', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/vms?query=web&powerState=running');
		await expect(page).toHaveURL('/vms?query=web&powerState=running');
		await expect(page.getByRole('dialog')).toHaveCount(0);

		await runPaletteCommand(page, 'Create instance');
		await expect(page).toHaveURL('/vms?query=web&powerState=running');
		await expect(page.getByRole('dialog', { name: /Create instance — Step 1 of 3/ })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);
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
		await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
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
		expect(storedBeforeLogout).toEqual([
			{ id: 'go-hosts', type: 'action', name: 'Go to Hosts' }
		]);
		expect(Object.keys(storedBeforeLogout[0]).sort()).toEqual(['id', 'name', 'type']);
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

	test('401 session expiry clears recents and session hints before returning to login', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');
		await runPaletteCommand(page, 'Go to Hosts');
		await expect(page).toHaveURL('/nodes');

		await page.unroute('**/v1/vms');
		await page.route('**/v1/vms', async (route) => {
			await route.fulfill({
				status: 401,
				contentType: 'application/json',
				body: JSON.stringify({ message: 'Session expired', code: 'UNAUTHORIZED' })
			});
		});

		await runPaletteCommand(page, 'Go to Instances');
		await expect(page).toHaveURL('/login');
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();
		expect(await page.evaluate(() => localStorage.getItem('chv-api-token'))).toBeNull();
		const cookies = await page.context().cookies();
		expect(cookies.find((cookie) => cookie.name === 'chv_logged_in')).toBeUndefined();
		expect(cookies.find((cookie) => cookie.name === 'chv_role')).toBeUndefined();
		await expect(paletteDialog(page)).toHaveCount(0);
	});

	test('password-change sign-out clears recents and session hints', async ({ page }) => {
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/auth/change-password', { changed: true });
		await gotoReady(page, '/change-password');
		await expect(page).toHaveURL('/change-password');

		// Seed account-scoped recents after the public route's initial cleanup so
		// the password-change handler itself must remove them on sign-out.
		await page.evaluate(() => {
			localStorage.setItem(
				'chv-recent-searches',
				JSON.stringify([{ id: 'vms', type: 'page', name: 'Instances' }])
			);
		});

		await page.getByLabel('Current Password').fill('old-password-123');
		await page.getByLabel('New Password', { exact: true }).fill('new-password-456');
		await page.getByLabel('Confirm New Password').fill('new-password-456');
		await page.getByRole('button', { name: /update password/i }).click();

		await expect(page).toHaveURL('/login');
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();
		expect(await page.evaluate(() => localStorage.getItem('chv-api-token'))).toBeNull();
		const cookies = await page.context().cookies();
		expect(cookies.find((cookie) => cookie.name === 'chv_logged_in')).toBeUndefined();
		expect(cookies.find((cookie) => cookie.name === 'chv_role')).toBeUndefined();
		await expect(paletteDialog(page)).toHaveCount(0);
	});

	test('account switch clears selection, recents, and cached inventory', async ({ page }) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		// Populate a cached /nodes list response and a selected instance.
		await runPaletteCommand(page, 'Go to Hosts');
		await expect(page).toHaveURL('/nodes');
		const oldVmLink = page
			.getByRole('navigation', { name: 'Primary' })
			.getByRole('link', { name: /web-server/ });
		await expect(oldVmLink).toBeVisible();
		await oldVmLink.click();
		await expect(page).toHaveURL('/vms/vm-1');
		await expect(page.getByRole('button', { name: 'Close inspector' })).toBeVisible();

		await page.getByRole('button', { name: /sign out/i }).click();
		await expect(page).toHaveURL('/login');
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();

		// Seed a stale recent after logout; the sign-in boundary must remove it.
		await page.evaluate(() => {
			localStorage.setItem(
				'chv-recent-searches',
				JSON.stringify([{ id: 'vm-1', type: 'vm', name: 'previous-tenant-vm' }])
			);
		});

		const newNodeId = 'node-2';
		await page.unroute('**/v1/nodes');
		await page.unroute('**/v1/vms');
		await mockApiResponse(page, '**/v1/nodes', {
			...mockNodes,
			items: [{ ...mockNodes.items[0], node_id: newNodeId, name: 'hv-02' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		await mockApiResponse(page, '**/v1/vms', {
			...mockVms,
			items: [
				{
					...mockVms.items[0],
					vm_id: 'vm-9',
					name: 'new-server',
					node_id: newNodeId
				}
			],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		await mockApiResponse(
			page,
			'**/v1/auth/login',
			{
				user: { username: 'operator-b', role: 'operator' },
				must_change_password: false
			},
			200,
			{
				'set-cookie':
					'chv_logged_in=1; Path=/; SameSite=Strict\nchv_role=operator; Path=/; SameSite=Strict'
			}
		);

		await page.getByLabel(/operator identity/i).fill('operator-b');
		await page.getByLabel(/access credential/i).fill('new-account-password');
		await page.getByRole('button', { name: /authenticate session/i }).click();
		await expect(page).toHaveURL('/');
		await waitForHydration(page);

		// The previous account's inspector selection and stored recents are gone.
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(0);
		expect(await page.evaluate(() => localStorage.getItem('chv-recent-searches'))).toBeNull();

		// Palette search reflects only the new account's loaded inventory.
		await openPaletteFromTrigger(page);
		const palette = paletteDialog(page);
		await expect(palette.getByTestId('search-coverage')).toContainText(/1 host, 1 instance/);
		const input = palette.getByRole('textbox', { name: 'Command search' });
		await input.fill('new-server');
		await expect(palette.getByRole('option', { name: /new-server/ })).toBeVisible();
		await input.fill('web-server');
		await expect(palette.getByText(/No results found for "web-server"/)).toBeVisible();
		await page.keyboard.press('Escape');

		// Revisit the cached list route; clearing the account cache forces a
		// fresh list fetch and shows only the new account's host.
		await runPaletteCommand(page, 'Go to Hosts');
		await expect(page).toHaveURL('/nodes');
		await expect(
			page.getByRole('table').getByRole('link', { name: 'hv-02' })
		).toBeVisible();
		await expect(
			page.getByRole('table').getByRole('link', { name: 'hv-01' })
		).toHaveCount(0);
	});
});
