import { test, expect, type Page } from '@playwright/test';
import { loginAsAdmin, mockApiResponse, waitForHydration, mockOverview } from './helpers';

const basePlacement = {
	schedulable: true,
	derived_health: 'healthy',
	evidence_age_seconds: 0,
	inventory_age_seconds: 0,
	cpu_threads: 16,
	memory_bytes: 68719476736,
	cpu_committed: 4,
	memory_committed: 34359738368,
	cpu_free: 12,
	memory_free: 34359738368,
	storage_classes: [],
	network_capabilities: [],
	labels: {}
};

const node = (
	node_id: string,
	name: string,
	state: string,
	health: string,
	placement: Record<string, unknown> = basePlacement
) => ({
	node_id,
	name,
	cluster: 'default',
	state,
	health,
	cpu: '16',
	memory: '64 GB',
	storage: '1 TB',
	network: '10 Gbps',
	version: 'v1.0.0',
	maintenance: false,
	active_tasks: 0,
	alerts: 0,
	hypervisor_capabilities: ['kvm'],
	schedulable: true,
	placement: { ...basePlacement, ...placement }
});

const fleetNodes = {
	items: [
		node('node-1', 'hv-01', 'TenantReady', 'healthy'),
		node('node-2', 'hv-02', 'TenantReady', 'healthy')
	],
	page: { page: 1, page_size: 100, total_items: 2 },
	filters: { applied: {} }
};

const fleetVms = {
	items: [
		{
			vm_id: 'vm-1',
			name: 'web-01',
			node_id: 'node-1',
			power_state: 'Running',
			desired_power_state: 'Running',
			observed_power_state: 'Running',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4 GiB',
			volume_count: 1,
			nic_count: 1,
			last_task: 'created',
			alerts: 0
		}
	],
	page: { page: 1, page_size: 100, total_items: 1 },
	filters: { applied: {} }
};

const taskList = {
	items: [
		{
			task_id: 'task-1',
			operation: 'CreateVm',
			status: 'Succeeded',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			finished_unix_ms: Date.now() - 1000,
			error_code: null,
			error_message: null
		}
	],
	page: { page: 1, page_size: 50, total_items: 1 },
	filters: { applied: {} }
};

async function installStreamControl(page: Page, initialMode: 'open' | 'error' | '401') {
	await page.addInitScript((mode) => {
		(window as any).__stream = { mode, fetchCount: 0, controllers: [] as unknown[] };
		const originalFetch = window.fetch.bind(window);
		window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
			const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
			if (url.includes('/v1/tasks/stream')) {
				const state = (window as any).__stream;
				state.fetchCount += 1;
				if (state.mode === 'error') {
					return new Response('stream unavailable', { status: 503 });
				}
				if (state.mode === '401') {
					return new Response('unauthorized', { status: 401 });
				}
				const stream = new ReadableStream({
					start(controller) {
						state.controllers.push(controller);
						init?.signal?.addEventListener('abort', () => {
							try {
								controller.error(new DOMException('Aborted', 'AbortError'));
							} catch {
								// already closed
							}
						});
					}
				});
				return new Response(stream, {
					status: 200,
					headers: { 'Content-Type': 'text/event-stream' }
				});
			}
			return originalFetch(input, init);
		};
	}, initialMode);
}

test.describe('Observation freshness and degraded live updates (#1124)', () => {
	test('retains last-known fleet, marks stale during offline refresh, and recovers', async ({ page }) => {
		await installStreamControl(page, 'open');
		let offline = false;
		let delayMs = 0;
		const wait = async () => {
			if (delayMs > 0) await new Promise((resolve) => setTimeout(resolve, delayMs));
		};
		await loginAsAdmin(page);
		await page.route('**/v1/overview', async (route) => {
			await wait();
			if (offline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(mockOverview)
			});
		});
		await page.route('**/v1/nodes', async (route) => {
			await wait();
			if (offline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(fleetNodes)
			});
		});
		await page.route('**/v1/vms', async (route) => {
			await wait();
			if (offline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(fleetVms)
			});
		});

		await page.goto('/');
		await waitForHydration(page);
		const nav = page.getByRole('navigation', { name: 'Primary' });
		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();
		await expect(page.getByTestId('update-live-status')).toContainText('Live updates connected');
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
		await expect(page.getByTestId('update-last-observed')).toContainText('Last observed:');
		await expect(page.getByTestId('update-last-observed')).not.toContainText('Loading');
		await expect(page.getByTestId('update-status')).not.toHaveAttribute('role', 'status');
		await expect(page.getByTestId('update-live-announcement')).toHaveAttribute('role', 'status');
		await expect(
			page.getByTestId('update-live-announcement').locator('button, a')
		).toHaveCount(0);
		await expect(
			page.locator('.briefing-note').filter({ hasText: 'Host observations are fresh' })
		).toBeVisible();

		offline = true;
		delayMs = 300;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('update-updating')).toContainText('Updating');
		await expect(page.getByTestId('update-stale')).toContainText('Data may be stale');
		await expect(page.getByTestId('update-live-announcement')).toContainText(
			'Data may be stale'
		);
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(
			page
				.locator('.briefing-note')
				.filter({ hasText: 'Host observations may be stale while refresh is unavailable' })
		).toBeVisible();
		await expect(
			page.locator('.briefing-note').filter({ hasText: 'Host observations are fresh' })
		).toHaveCount(0);
		// Last-known inventory remains visible through the outage.
		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();

		// Repeated failure retains the data and keeps stale age visible.
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('update-stale')).toBeVisible();
		await expect(nav.getByRole('link', { name: 'hv-01' })).toBeVisible();

		offline = false;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('update-last-fetch')).not.toContainText('Never');
		await expect(
			page.locator('.briefing-note').filter({ hasText: 'Host observations are fresh' })
		).toBeVisible();
	});

	test('dashboard stale notice is scoped off-route and remains visible on offline return until recovery', async ({ page }) => {
		await installStreamControl(page, 'open');
		let overviewOffline = false;
		await loginAsAdmin(page);
		await page.route('**/v1/overview', async (route) => {
			if (overviewOffline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'overview offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(mockOverview)
			});
		});
		await page.route('**/v1/nodes', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(fleetNodes)
			});
		});
		await page.route('**/v1/vms', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(fleetVms)
			});
		});

		await page.goto('/');
		await waitForHydration(page);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);

		overviewOffline = true;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(page.getByTestId('update-stale')).toBeVisible();

		const nav = page.getByRole('navigation', { name: 'Primary' });
		await nav.getByRole('link', { name: 'Instances' }).click();
		await expect(page).toHaveURL(/\/vms$/);
		// The dashboard-specific stale banner is route-scoped, but the preserved
		// overview fallback keeps the global stale indicator honest off-route
		// until that cache key is revalidated successfully.
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('update-stale')).toBeVisible();

		// Returning while the overview endpoint is still offline must revalidate
		// immediately and keep the stale banner/chip visible until recovery.
		await nav.getByRole('link', { name: 'Overview' }).click();
		await expect(page).toHaveURL(/\/$/);
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(page.getByTestId('update-stale')).toBeVisible();

		overviewOffline = false;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
	});

	test('dashboard mount, offline return, and refresh each acquire overview once', async ({ page }) => {
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		let overviewOffline = false;
		let overviewRequests = 0;
		await page.route('**/v1/overview', async (route) => {
			overviewRequests += 1;
			if (overviewOffline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'overview offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(mockOverview)
			});
		});
		await mockApiResponse(page, '**/v1/nodes', fleetNodes);
		await mockApiResponse(page, '**/v1/vms', fleetVms);

		await page.goto('/');
		await waitForHydration(page);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
		await expect(page.locator('.cockpit-metrics').getByText('Hosts', { exact: true })).toBeVisible();
		expect(overviewRequests).toBe(1);

		const nav = page.getByRole('navigation', { name: 'Primary' });
		await nav.getByRole('link', { name: 'Instances' }).click();
		await expect(page).toHaveURL(/\/vms$/);

		overviewOffline = true;
		await nav.getByRole('link', { name: 'Overview' }).click();
		await expect(page).toHaveURL(/\/$/);
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(page.getByTestId('update-stale')).toBeVisible();
		expect(overviewRequests).toBe(2);

		overviewOffline = false;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
		expect(overviewRequests).toBe(3);
	});

	test('retains stale notice when a previously successful empty overview fails refresh', async ({ page }) => {
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		let overviewOffline = false;
		const emptyOverview = {
			clusters_total: 0,
			clusters_healthy: 0,
			clusters_degraded: 0,
			nodes_total: 0,
			nodes_degraded: 0,
			vms_running: 0,
			vms_desired_running: 0,
			vms_observed_running: 0,
			vms_observed_known: 0,
			vms_observed_unknown: 0,
			vms_total: 0,
			active_tasks: 0,
			unresolved_alerts: 0,
			maintenance_nodes: 0,
			capacity_hotspots: 0,
			alerts: [],
			recent_tasks: []
		};
		const emptyList = {
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 },
			filters: { applied: {} }
		};
		await page.route('**/v1/overview', async (route) => {
			if (overviewOffline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'overview offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(emptyOverview)
			});
		});
		await mockApiResponse(page, '**/v1/nodes', emptyList);
		await mockApiResponse(page, '**/v1/vms', emptyList);
		await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
		await page.route(/\/v1\/tasks(\?.*)?$/, (route) =>
			route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(emptyList)
			})
		);

		await page.goto('/');
		await waitForHydration(page);
		await expect(page.getByText('No resources yet', { exact: true })).toBeVisible();
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);

		overviewOffline = true;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(page.getByTestId('update-stale')).toBeVisible();
		await expect(page.getByText('No resources yet', { exact: true })).toBeVisible();

		overviewOffline = false;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
	});

	test('initial all-offline dashboard shows unavailable without stale banner or chip', async ({ page }) => {
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const offline = {
			status: 503,
			contentType: 'application/json',
			body: JSON.stringify({ message: 'offline' })
		};
		await page.route('**/v1/overview', (route) => route.fulfill(offline));
		await page.route('**/v1/nodes', (route) => route.fulfill(offline));
		await page.route('**/v1/vms', (route) => route.fulfill(offline));

		await page.goto('/');
		await waitForHydration(page);
		await expect(page.getByText('Overview unavailable', { exact: true })).toBeVisible();
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
	});

	test('hover preloading does not fetch overview or prune active route failures before navigation', async ({ page }) => {
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		let overviewRequests = 0;
		await page.route('**/v1/overview', async (route) => {
			overviewRequests += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(mockOverview)
			});
		});
		await mockApiResponse(page, '**/v1/nodes', fleetNodes);
		await page.route('**/v1/vms', async (route) => {
			const body = route.request().postDataJSON() as { page_size?: number };
			if (body?.page_size === 50) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'instances list offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(fleetVms)
			});
		});

		await page.goto('/vms');
		await waitForHydration(page);
		await expect(page.getByTestId('update-stale')).toBeVisible();
		expect(overviewRequests).toBe(0);

		const nav = page.getByRole('navigation', { name: 'Primary' });
		const overviewLink = nav.getByRole('link', { name: 'Overview' });
		await overviewLink.hover();
		await page.waitForTimeout(300);
		await expect(page).toHaveURL(/\/vms$/);
		expect(overviewRequests).toBe(0);
		// Hovering the destination route must not steal the active key or prune
		// the active instances-list failure record.
		await expect(page.getByTestId('update-stale')).toBeVisible();

		await overviewLink.click();
		await expect(page).toHaveURL(/\/$/);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
		expect(overviewRequests).toBe(1);
		await expect(page.locator('.cockpit-metrics').getByText('Hosts', { exact: true })).toBeVisible();
	});

	test('stream failure falls back to polling and recovers without duplicate streams', async ({ page }) => {
		await installStreamControl(page, 'error');
		let taskPolls = 0;
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/nodes', fleetNodes);
		await mockApiResponse(page, '**/v1/vms', fleetVms);
		await page.route(/\/v1\/tasks(\?.*)?$/, async (route) => {
			taskPolls += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(taskList)
			});
		});

		await page.goto('/');
		await waitForHydration(page);

		const liveStatus = page.getByTestId('update-live-status');
		await expect(liveStatus).toContainText('Live updates unavailable/polling');
		await expect(liveStatus).toHaveAttribute('data-transport', 'polling');
		await expect(page.getByTestId('update-poll-state')).toContainText('Poll pending');
		// Let the 10 s fallback poll actually run and confirm it delivers updates.
		await expect(page.getByTestId('update-poll-state')).toContainText('Poll succeeded', {
			timeout: 12_000
		});
		expect(taskPolls).toBeGreaterThanOrEqual(1);

		const attemptsBeforeRecovery = await page.evaluate(
			() => (window as any).__stream.fetchCount
		);
		await page.evaluate(() => {
			(window as any).__stream.mode = 'open';
		});
		await expect(liveStatus).toContainText('Live updates connected', { timeout: 10_000 });
		await expect(liveStatus).toHaveAttribute('data-transport', 'sse');
		await expect(page.getByTestId('update-poll-state')).toHaveCount(0);
		await page.waitForTimeout(1_300);
		// Exactly one recovery stream opened; polling stopped and did not stack a second SSE.
		expect(await page.evaluate(() => (window as any).__stream.fetchCount)).toBe(
			attemptsBeforeRecovery + 1
		);
		expect(await page.evaluate(() => (window as any).__stream.controllers.length)).toBe(1);
	});

	test('stale agent observations and missing observations are never shown as healthy', async ({ page }) => {
		const nodes = {
			items: [
				node('node-stale', 'hv-stale', 'TenantReady', 'healthy', {
					evidence_age_seconds: 120,
					inventory_age_seconds: 10
				}),
				node('node-unknown', 'hv-unknown', 'Unknown', 'unknown', {
					evidence_age_seconds: null,
					inventory_age_seconds: null
				})
			],
			page: { page: 1, page_size: 100, total_items: 2 },
			filters: { applied: {} }
		};
		const vms = {
			items: [
				{
					vm_id: 'vm-missing',
					name: 'pending-vm',
					node_id: 'node-stale',
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: null,
					power_state_source: 'unknown',
					health: 'unknown',
					cpu: '2',
					memory: '4 GiB',
					volume_count: 1,
					nic_count: 1,
					last_task: 'created',
					alerts: 0
				}
			],
			page: { page: 1, page_size: 100, total_items: 1 },
			filters: { applied: {} }
		};
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/nodes', nodes);
		await mockApiResponse(page, '**/v1/vms', vms);
		await page.route('**/v1/nodes/get', async (route) => {
			const request = route.request().postDataJSON() as { node_id?: string };
			const requestedId = request?.node_id;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					state: 'ready',
					summary: {
						node_id: requestedId ?? 'node-stale',
						name: requestedId === 'node-stale' ? 'hv-stale' : 'hv-unknown',
						cluster: 'default',
						state: requestedId === 'node-stale' ? 'TenantReady' : 'Unknown',
						health: requestedId === 'node-stale' ? 'healthy' : 'unknown',
						version: 'v1.0.0',
						cpu: '16',
						memory: '64 GB',
						storage: '1 TB',
						network: '10 Gbps',
						maintenance: false,
						scheduling: true,
						placement:
							requestedId === 'node-stale'
								? { ...basePlacement, evidence_age_seconds: 120, inventory_age_seconds: 10 }
								: { ...basePlacement, derived_health: 'unknown', evidence_age_seconds: null, inventory_age_seconds: null }
					},
					hostedVms: [],
					recentTasks: [],
					configuration: []
				})
			});
		});

		await page.goto('/nodes');
		await waitForHydration(page);
		const table = page.getByRole('table');
		const staleRow = table.getByRole('row').filter({ hasText: 'hv-stale' });
		await expect(staleRow).toContainText('stale observation');
		await expect(staleRow).toContainText('2m ago (stale)');
		await expect(staleRow.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(staleRow.locator('[data-tone="warning"]')).toHaveCount(2);

		const unknownRow = table.getByRole('row').filter({ hasText: 'hv-unknown' });
		await expect(unknownRow).toContainText('Not observed');
		await expect(unknownRow).not.toContainText('Offline');
		await expect(unknownRow.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(unknownRow.locator('[data-tone="unknown"]')).toHaveCount(2);

		const nav = page.getByRole('navigation', { name: 'Primary' });
		await expect(
			nav.getByRole('link', { name: 'hv-stale' }).locator('[data-status]')
		).toHaveAttribute('data-status', 'unknown');
		await expect(
			nav.getByRole('link', { name: 'hv-unknown' }).locator('[data-status]')
		).toHaveAttribute('data-status', 'unknown');

		await expect(page.getByTestId('update-stale')).toContainText('Data may be stale');
		await expect(page.getByTestId('update-last-observed')).toContainText('stale');

		await staleRow.getByRole('link', { name: 'hv-stale' }).click();
		await expect(page).toHaveURL(/\/nodes\/node-stale$/);
		const detailHeader = page.locator('.inventory-page > header');
		await expect(detailHeader).toContainText('stale observation');
		await expect(detailHeader.locator('[data-tone]')).toHaveAttribute('data-tone', 'warning');
		await expect(page.getByText('Healthy health signal not confirmed by fresh observation')).toBeVisible();
		await expect(page.getByText('Health reported healthy')).toHaveCount(0);

		await page.goto('/vms');
		await waitForHydration(page);
		const vmRow = page.getByRole('row').filter({ hasText: 'pending-vm' });
		await expect(vmRow).toContainText('Not observed');
		await expect(vmRow).not.toContainText('Running');
		const metrics = page.getByTestId('inventory-metrics');
		await expect(metrics.locator('[data-scope="observed running (page)"] strong')).toHaveText('0');
		await expect(metrics.locator('[data-scope="desired running (page)"] strong')).toHaveText('1');
		await page.getByRole('button', { name: 'About Observed running (page)' }).focus();
		await expect(page.getByRole('tooltip')).toContainText('1 of 1 instances on this page have no observation');
	});

	test('active route failure stays stale through inventory success and clears off-route or on recovery', async ({ page }) => {
		await installStreamControl(page, 'open');
		let vmsListOffline = true;
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/nodes', fleetNodes);
		await page.route('**/v1/vms', async (route) => {
			const body = route.request().postDataJSON() as { page_size?: number };
			if (body?.page_size === 50 && vmsListOffline) {
				await route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ message: 'instances list offline' })
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(fleetVms)
			});
		});

		await page.goto('/vms');
		await waitForHydration(page);
		// Inventory (page_size 100) succeeds while the active route list
		// (page_size 50) fails; the route failure must keep the stale marker.
		await expect(page.getByTestId('update-stale')).toBeVisible();

		const nav = page.getByRole('navigation', { name: 'Primary' });
		await nav.getByRole('link', { name: 'Overview' }).click();
		await expect(page).toHaveURL(/\/$/);
		await expect(page.getByTestId('update-stale')).toHaveCount(0);

		await nav.getByRole('link', { name: 'Instances' }).click();
		await expect(page).toHaveURL(/\/vms$/);
		await expect(page.getByTestId('update-stale')).toBeVisible();

		vmsListOffline = false;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('update-stale')).toHaveCount(0);
		await expect(page.getByRole('row').filter({ hasText: 'web-01' })).toBeVisible();
	});

	test('auth expiry stops unauthorized updates and offers the re-login flow', async ({ page }) => {
		await installStreamControl(page, '401');
		let taskPolls = 0;
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, '**/v1/nodes', fleetNodes);
		await mockApiResponse(page, '**/v1/vms', fleetVms);
		await page.route(/\/v1\/tasks(\?.*)?$/, async (route) => {
			taskPolls += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(taskList)
			});
		});

		await page.goto('/');
		await waitForHydration(page);

		await expect(page.getByTestId('relogin-link')).toBeVisible();
		await expect(page.getByTestId('relogin-link')).toHaveAttribute('href', '/login');
		await expect(page.getByTestId('update-live-status')).toContainText('Live updates unavailable');
		await expect(page.getByTestId('refresh-data')).toHaveCount(0);

		const cookies = await page.context().cookies();
		expect(cookies.find((cookie) => cookie.name === 'chv_logged_in')).toBeUndefined();

		await page.waitForTimeout(1_500);
		expect(await page.evaluate(() => (window as any).__stream.fetchCount)).toBe(1);
		expect(taskPolls).toBe(0);
	});
});
