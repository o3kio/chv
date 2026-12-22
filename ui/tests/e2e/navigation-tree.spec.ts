import { test, expect, type Page } from '@playwright/test';
import { loginAsAdmin, mockApiResponse, mockNodeDetail, waitForHydration } from './helpers';

const node = (node_id: string, name: string, state = 'online') => ({
	node_id,
	name,
	cluster: 'default',
	state,
	health: 'healthy',
	cpu: '16',
	memory: '64 GB',
	storage: '1 TB',
	network: '10 Gbps',
	version: 'v1.0.0',
	maintenance: false,
	active_tasks: 0,
	alerts: 0,
	hypervisor_capabilities: ['kvm']
});

const vm = (
	vm_id: string,
	name: string,
	node_id: string,
	observed: string | null = 'Running'
) => ({
	vm_id,
	name,
	node_id,
	power_state: observed ?? 'Running',
	desired_power_state: 'Running',
	observed_power_state: observed,
	health: 'healthy',
	cpu: '2',
	memory: '4 GB',
	volume_count: 1,
	nic_count: 1,
	last_task: 'created',
	alerts: 0
});

const multiHostNodes = {
	items: [node('node-1', 'hv-01'), node('node-2', 'hv-02')],
	page: { page: 1, page_size: 100, total_items: 2 },
	filters: { applied: {} }
};

const multiHostVms = {
	items: [
		vm('vm-db', 'database-01', 'node-1'),
		vm('vm-web', 'web-01', 'node-2', 'Stopped'),
		vm('vm-pending', 'pending-01', '')
	],
	page: { page: 1, page_size: 100, total_items: 3 },
	filters: { applied: {} }
};

const emptyList = {
	items: [],
	page: { page: 1, page_size: 100, total_items: 0 },
	filters: { applied: {} }
};

const mockOverview = {
	vms_total: 3,
	nodes_total: 2,
	alerts: [],
	recent_tasks: []
};

async function setupFleet(
	page: Page,
	nodes: unknown = multiHostNodes,
	vms: unknown = multiHostVms
) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
	await mockApiResponse(page, '**/v1/nodes', nodes);
	await mockApiResponse(page, '**/v1/vms', vms);
	await page.goto('/');
	await waitForHydration(page);
}

test.describe('Infrastructure tree search and navigation (#1120)', () => {
	test('instance search keeps its differently named host ancestor', async ({ page }) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });

		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();

		await page.getByPlaceholder('Search resources...').fill('database');

		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'hv-02' })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: /web-01/ })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: /pending-01/ })).toHaveCount(0);
		await expect(page.getByTestId('nav-unassigned-branch')).toHaveCount(0);
		await expect(page.getByText('No hosts enrolled.')).toHaveCount(0);
	});

	test('host search exposes children and matching is case-insensitive', async ({ page }) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });

		await page.getByPlaceholder('Search resources...').fill('  HV-02 ');

		await expect(nav.getByRole('link', { name: 'hv-02' })).toBeVisible();
		await expect(nav.getByRole('link', { name: /web-01/ })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'hv-01' })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);
	});

	test('clearing search restores user expansion state', async ({ page }) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		const search = page.getByPlaceholder('Search resources...');

		const collapseHv01 = nav.getByRole('button', { name: 'Collapse host hv-01' });
		await expect(collapseHv01).toHaveAttribute('aria-expanded', 'true');
		await collapseHv01.click();
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-01' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);

		// A matching descendant forces its ancestor open for the search.
		await search.fill('database');
		await expect(
			nav.getByRole('button', { name: 'Collapse host hv-01' })
		).toHaveAttribute('aria-expanded', 'true');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();

		// Clearing search returns to the user's collapsed host branch.
		await search.fill('');
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-01' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: /web-01/ })).toBeVisible();
	});

	test('search-time collapse overrides reset when the query changes or is cleared', async ({
		page
	}) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		const search = page.getByPlaceholder('Search resources...');

		await search.fill('database');
		await expect(
			nav.getByRole('button', { name: 'Collapse host hv-01' })
		).toHaveAttribute('aria-expanded', 'true');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();

		// Collapsing during search is a temporary override, not a normal mutation.
		await nav.getByRole('button', { name: 'Collapse host hv-01' }).click();
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-01' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);

		// Whitespace changes that normalize to the same query keep the override.
		await search.fill('  database  ');
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-01' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);

		// Changing the query resets overrides so the new matching host is expanded.
		await search.fill('hv-01');
		await expect(
			nav.getByRole('button', { name: 'Collapse host hv-01' })
		).toHaveAttribute('aria-expanded', 'true');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();

		// A fresh search-time collapse also resets when search is cleared.
		await nav.getByRole('button', { name: 'Collapse host hv-01' }).click();
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);
		await search.fill('');
		await expect(
			nav.getByRole('button', { name: 'Collapse host hv-01' })
		).toHaveAttribute('aria-expanded', 'true');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'hv-02' })).toBeVisible();
	});

	test('Design group still toggles while infrastructure search is active', async ({ page }) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		const designToggle = nav.getByRole('button', { name: 'Design' });
		const designerLink = nav.getByTestId('nav-architecture-designer');

		await page.getByPlaceholder('Search resources...').fill('database');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();
		await expect(designToggle).toHaveAttribute('aria-expanded', 'true');
		await expect(designerLink).toBeVisible();

		await designToggle.click();
		await expect(designToggle).toHaveAttribute('aria-expanded', 'false');
		await expect(designerLink).toHaveCount(0);
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();

		await designToggle.click();
		await expect(designToggle).toHaveAttribute('aria-expanded', 'true');
		await expect(designerLink).toBeVisible();
	});

	test('unassigned branch renders only from real unassigned inventory', async ({ page }) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });

		const unassigned = page.getByTestId('nav-unassigned-branch');
		await expect(unassigned).toBeVisible();
		await expect(unassigned).toContainText('Unassigned');
		await expect(unassigned).toContainText('Placement pending');
		await expect(nav.getByRole('link', { name: /pending-01/ })).toBeVisible();

		await page.getByPlaceholder('Search resources...').fill('pending');
		await expect(page.getByTestId('nav-unassigned-branch')).toBeVisible();
		await expect(nav.getByRole('link', { name: /pending-01/ })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'hv-01' })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: 'hv-02' })).toHaveCount(0);
	});

	test('successful empty inventory is distinct from a search miss', async ({ page }) => {
		await setupFleet(page, emptyList, emptyList);

		await expect(page.getByTestId('nav-empty')).toHaveText('No hosts enrolled.');
		await expect(page.getByTestId('nav-unassigned-branch')).toHaveCount(0);
		await expect(page.getByTestId('nav-search-empty')).toHaveCount(0);

		await page.getByPlaceholder('Search resources...').fill('anything');
		await expect(page.getByTestId('nav-search-empty')).toContainText(
			'No resources match "anything".'
		);
		await expect(page.getByText('No hosts enrolled.')).toHaveCount(0);
	});

	test('no-result search does not claim the fleet is empty', async ({ page }) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		const search = page.getByPlaceholder('Search resources...');

		await search.fill('does-not-exist');

		await expect(page.getByTestId('nav-search-empty')).toContainText(
			'No resources match "does-not-exist".'
		);
		await expect(page.getByText('No hosts enrolled.')).toHaveCount(0);
		await expect(nav.getByRole('link', { name: 'hv-01' })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveCount(0);

		await search.fill('');
		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'hv-02' })).toBeVisible();
		await expect(page.getByTestId('nav-search-empty')).toHaveCount(0);
	});

	test('failed inventory load is shown honestly and can be retried', async ({ page }) => {
		let fail = true;
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
		await page.route('**/v1/nodes', async (route) => {
			if (fail) {
				await route.fulfill({
					status: 500,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'inventory backend unavailable' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(multiHostNodes)
			});
		});
		await page.route('**/v1/vms', async (route) => {
			if (fail) {
				await route.fulfill({
					status: 500,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'inventory backend unavailable' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(multiHostVms)
			});
		});
		await page.goto('/');
		await waitForHydration(page);

		const error = page.getByTestId('nav-inventory-error');
		await expect(error).toBeVisible();
		await expect(error).toContainText('Unable to load fleet inventory.');
		await expect(error).toContainText('inventory backend unavailable');
		await expect(page.getByText('No hosts enrolled.')).toHaveCount(0);

		fail = false;
		await error.getByRole('button', { name: 'Retry' }).click();
		await expect(page.getByRole('navigation', { name: 'Primary' }).getByRole('link', { name: 'hv-01' })).toBeVisible();
		await expect(page.getByTestId('nav-inventory-error')).toHaveCount(0);
	});

	test('host link navigates while expand control stays separate', async ({ page }) => {
		await setupFleet(page);
		await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
		const nav = page.getByRole('navigation', { name: 'Primary' });

		const toggle = nav.getByRole('button', { name: 'Collapse host hv-01' });
		await toggle.focus();
		await page.keyboard.press('Enter');
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-01' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(page).toHaveURL('/');

		await nav.getByRole('link', { name: 'hv-01' }).click();
		await expect(page).toHaveURL(/\/nodes\/node-1$/);
		await expect(nav.getByRole('link', { name: 'hv-01' })).toHaveAttribute('aria-current', 'page');
	});

	test('VM detail marks only the instance link as the current page', async ({ page }) => {
		await setupFleet(page);
		await mockApiResponse(page, '**/v1/vms/get', {
			summary: {
				vm_id: 'vm-db',
				name: 'database-01',
				node_id: 'node-1',
				power_state: 'running',
				health: 'healthy',
				cpu: '2',
				memory: '4 GB',
				attached_volumes: [],
				attached_nics: [],
				recent_tasks: [],
				snapshot_count: 0
			}
		});
		const nav = page.getByRole('navigation', { name: 'Primary' });

		await nav.getByRole('link', { name: /database-01/ }).click();
		await expect(page).toHaveURL(/\/vms\/vm-db$/);
		await expect(nav.getByRole('link', { name: /database-01/ })).toHaveAttribute(
			'aria-current',
			'page'
		);
		await expect(nav.getByRole('link', { name: /^Instances/ })).not.toHaveAttribute(
			'aria-current',
			'page'
		);
		await expect(nav.locator('[aria-current="page"]')).toHaveCount(1);
	});

	test('instance actions are reachable by keyboard and pointer, not context-menu-only', async ({
		page
	}) => {
		await setupFleet(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		const kebab = nav.getByRole('button', { name: 'Actions for instance database-01' });
		await expect(kebab).toHaveAttribute('aria-expanded', 'false');

		await kebab.focus();
		await page.keyboard.press('Enter');

		const menu = page.getByRole('menu', { name: 'Actions for instance database-01' });
		await expect(menu).toBeVisible();
		await expect(kebab).toHaveAttribute('aria-expanded', 'true');
		const openItem = menu.getByRole('menuitem', { name: 'Open' });
		const consoleItem = menu.getByRole('menuitem', { name: 'Console' });
		const startItem = menu.getByRole('menuitem', { name: /^Start/ });
		const pauseItem = menu.getByRole('menuitem', { name: /^Pause/ });
		const restartItem = menu.getByRole('menuitem', { name: /^Restart/ });
		const shutdownItem = menu.getByRole('menuitem', { name: /^Shutdown/ });
		const deleteItem = menu.getByRole('menuitem', { name: 'Delete' });
		await expect(openItem).toBeFocused();

		await page.keyboard.press('ArrowDown');
		await expect(consoleItem).toBeFocused();
		// Disabled actions remain focusable so their reasons are discoverable.
		await page.keyboard.press('ArrowDown');
		await expect(startItem).toBeFocused();
		await expect(startItem).toHaveAttribute('aria-disabled', 'true');
		await page.keyboard.press('ArrowDown');
		await expect(pauseItem).toBeFocused();
		await page.keyboard.press('ArrowDown');
		await expect(restartItem).toBeFocused();
		await page.keyboard.press('ArrowDown');
		await expect(shutdownItem).toBeFocused();
		await page.keyboard.press('End');
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('ArrowDown');
		await expect(openItem).toBeFocused();
		await page.keyboard.press('ArrowUp');
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('Home');
		await expect(openItem).toBeFocused();
		await page.keyboard.press('ArrowUp');
		await expect(deleteItem).toBeFocused();

		await page.keyboard.press('Escape');
		await expect(menu).toHaveCount(0);
		await expect(kebab).toHaveAttribute('aria-expanded', 'false');
		await expect(kebab).toBeFocused();

		const webKebab = nav.getByRole('button', { name: 'Actions for instance web-01' });
		await expect(webKebab).toHaveAttribute('aria-expanded', 'false');
		await webKebab.click();
		await expect(page.getByRole('menu', { name: 'Actions for instance web-01' })).toBeVisible();
		await expect(webKebab).toHaveAttribute('aria-expanded', 'true');
	});

	test('failed refresh keeps focus and expansion state while surfacing an error', async ({
		page
	}) => {
		let failRefresh = false;
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
		await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
		await page.route('**/v1/nodes', async (route) => {
			if (failRefresh) {
				await route.fulfill({
					status: 500,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'refresh failed' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(multiHostNodes)
			});
		});
		await page.route('**/v1/vms', async (route) => {
			if (failRefresh) {
				await route.fulfill({
					status: 500,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'refresh failed' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(multiHostVms)
			});
		});
		await page.goto('/');
		await waitForHydration(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();

		await nav.getByRole('link', { name: 'hv-01' }).click();
		await expect(page).toHaveURL(/\/nodes\/node-1$/);
		await nav.getByRole('button', { name: 'Collapse host hv-02' }).click();
		const hostLink = nav.getByRole('link', { name: 'hv-01' });
		await hostLink.focus();
		await expect(hostLink).toBeFocused();

		// Every request from here on fails; wait for the actual failed refresh
		// state rather than racing a request counter.
		failRefresh = true;
		const refreshError = page.getByTestId('nav-refresh-error');
		await expect(refreshError).toBeVisible({ timeout: 15000 });
		await expect(refreshError).toContainText('refresh failed');
		await expect(hostLink).toBeFocused();
		await expect(hostLink).toHaveAttribute('aria-current', 'page');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-02' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(page.getByText('No hosts enrolled.')).toHaveCount(0);

		failRefresh = false;
		await refreshError.getByRole('button', { name: 'Retry' }).click();
		await expect(refreshError).toHaveCount(0);
		await expect(hostLink).toBeVisible();
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-02' })
		).toHaveAttribute('aria-expanded', 'false');
	});

	test('successful refresh keeps focus and user expansion state', async ({ page }) => {
		const refreshedVms = {
			items: [...multiHostVms.items, vm('vm-db-2', 'database-02', 'node-1')],
			page: { page: 1, page_size: 100, total_items: 4 },
			filters: { applied: {} }
		};
		let vmsRequests = 0;
		let refreshArmed = false;
		let releaseRefresh = () => {};
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
		await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
		await mockApiResponse(page, '**/v1/nodes', multiHostNodes);
		await page.route('**/v1/vms', async (route) => {
			vmsRequests += 1;
			if (vmsRequests === 1) {
				await route.fulfill({
					status: 200,
					contentType: 'application/json',
					body: JSON.stringify(multiHostVms)
				});
				return;
			}
			if (!refreshArmed) {
				await new Promise<void>((resolve) => {
					releaseRefresh = resolve;
				});
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(refreshedVms)
			});
		});
		await page.goto('/');
		await waitForHydration(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();
		await expect(nav.getByRole('link', { name: /database-02/ })).toHaveCount(0);

		await nav.getByRole('button', { name: 'Collapse host hv-02' }).click();
		await nav.getByRole('link', { name: 'hv-01' }).click();
		await expect(page).toHaveURL(/\/nodes\/node-1$/);
		const hostLink = nav.getByRole('link', { name: 'hv-01' });
		await hostLink.focus();
		await expect(hostLink).toBeFocused();

		// Let the polling refresh complete with updated inventory and verify
		// the focused link and user-collapsed branch survive reconciliation.
		refreshArmed = true;
		releaseRefresh();
		await expect(nav.getByRole('link', { name: /database-02/ })).toBeVisible({
			timeout: 15000
		});
		await expect(hostLink).toBeFocused();
		await expect(hostLink).toHaveAttribute('aria-current', 'page');
		await expect(nav.getByRole('link', { name: /database-01/ })).toBeVisible();
		await expect(
			nav.getByRole('button', { name: 'Expand host hv-02' })
		).toHaveAttribute('aria-expanded', 'false');
		await expect(nav.getByRole('link', { name: /web-01/ })).toHaveCount(0);
	});
});
