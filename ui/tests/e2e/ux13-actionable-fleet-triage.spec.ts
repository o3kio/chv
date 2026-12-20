import { test, expect, type Page, type Route } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { loginAsAdmin, waitForHydration } from './helpers';

const GiB = 1024 ** 3;

const EMPTY_LIST = {
	items: [],
	page: { page: 1, page_size: 100, total_items: 0 },
	filters: { applied: {} }
};

function makeNode(
	nodeId: string,
	name: string,
	placement: Record<string, unknown> | null
) {
	return {
		node_id: nodeId,
		name,
		cluster: 'default',
		state: placement ? 'TenantReady' : 'Unknown',
		health: placement ? 'healthy' : 'unknown',
		cpu: '10',
		memory: '20 GiB',
		storage: '1 TB',
		network: '10 Gbps',
		version: 'v1.0.0',
		maintenance: false,
		active_tasks: 0,
		alerts: 0,
		hypervisor_capabilities: ['kvm'],
		schedulable: Boolean(placement),
		observation_age_seconds: placement?.evidence_age_seconds ?? null,
		inventory_age_seconds: placement?.inventory_age_seconds ?? null,
		placement
	};
}

function makeVm(vmId: string, name: string, nodeId: string, overrides: Record<string, unknown> = {}) {
	return {
		vm_id: vmId,
		name,
		node_id: nodeId,
		power_state: 'Stopped',
		desired_power_state: 'Stopped',
		observed_power_state: 'Stopped',
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '2',
		memory: '4 GiB',
		volume_count: 1,
		nic_count: 1,
		last_task: 'created',
		alerts: 0,
		...overrides
	};
}

function makeOverview(overrides: Record<string, unknown> = {}) {
	return {
		clusters_total: 1,
		clusters_healthy: 1,
		clusters_degraded: 0,
		nodes_total: 1,
		nodes_degraded: 0,
		vms_running: 1,
		vms_desired_running: 1,
		vms_observed_running: 1,
		vms_observed_known: 2,
		vms_observed_unknown: 0,
		vms_total: 2,
		active_tasks: 0,
		unresolved_alerts: 0,
		maintenance_nodes: 0,
		capacity_hotspots: 0,
		alerts: [],
		recent_tasks: [],
		...overrides
	};
}

function emptyOverview() {
	return {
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
}

function makeIncident(overrides: Record<string, unknown> = {}) {
	return {
		alert_id: 'alert-1',
		status: 'firing',
		severity: 'critical',
		rule_id: 'rule-node-cpu',
		rule_revision: 1,
		dedup_key: 'node-cpu:node-hot',
		target_kind: 'node',
		target_id: 'node-hot',
		node_id: 'node-hot',
		message: 'Node CPU allocation saturated',
		last_observed: '9 / 10 threads committed (90.0%)',
		opened_at: '2026-12-20T00:00:00Z',
		acknowledged_at: null,
		acknowledged_by: null,
		silenced_until_ms: null,
		silenced_by: null,
		pending_since_ms: null,
		first_occurrence_ms: null,
		last_occurrence_ms: null,
		evidence_from_ms: null,
		evidence_to_ms: null,
		resolved_at: null,
		...overrides
	};
}

const healthyNode = makeNode('node-1', 'hv-01', {
	schedulable: true,
	derived_health: 'healthy',
	evidence_age_seconds: 0,
	inventory_age_seconds: 0,
	cpu_threads: 16,
	cpu_committed: 4,
	cpu_free: 12,
	memory_bytes: 64 * GiB,
	memory_committed: 32 * GiB,
	memory_free: 32 * GiB
});

const healthyNodes = {
	items: [healthyNode],
	page: { page: 1, page_size: 100, total_items: 1 },
	filters: { applied: {} }
};

const healthyVms = {
	items: [
		makeVm('vm-1', 'web-01', 'node-1', {
			power_state: 'Running',
			desired_power_state: 'Running',
			observed_power_state: 'Running'
		}),
		makeVm('vm-2', 'db-01', 'node-1')
	],
	page: { page: 1, page_size: 100, total_items: 2 },
	filters: { applied: {} }
};

async function json(route: Route, status: number, body: unknown) {
	await route.fulfill({
		status,
		contentType: 'application/json',
		body: JSON.stringify(body)
	});
}

async function installStreamControl(page: Page, mode: 'open' | 'error') {
	await page.addInitScript((initialMode) => {
		const state = { mode: initialMode, fetchCount: 0, controllers: [] as unknown[] };
		(window as any).__ux13Stream = state;
		const originalFetch = window.fetch.bind(window);
		window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
			const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
			if (url.includes('/v1/tasks/stream')) {
				state.fetchCount += 1;
				if (state.mode === 'error') {
					return new Response('stream unavailable', { status: 503 });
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
	}, mode);
}

interface FixtureOptions {
	overview: Record<string, unknown>;
	nodes: unknown;
	vms: unknown;
	incidents?: Record<string, unknown>[];
	incidentsTotal?: number;
	health?: Record<string, unknown>;
	state?: { offline: boolean };
	incidentRequests?: { count: number };
}

function monitoringHealth(overrides: Record<string, unknown> = {}) {
	return {
		schema_version: 1,
		available: true,
		degraded_reason: null,
		last_ingest_at_ms: Date.now() - 5_000,
		accepted_batches: 12,
		duplicate_batches: 1,
		rejected_batches: 0,
		unavailable_batches: 0,
		headroom_bytes: 2 * GiB,
		headroom_probe_failed: false,
		raw_samples: 420,
		generated_at_ms: Date.now(),
		...overrides
	};
}

async function installFixtures(page: Page, options: FixtureOptions) {
	const state = options.state ?? { offline: false };
	await page.route('**/v1/overview', async (route) => {
		if (state.offline) {
			await json(route, 503, { message: 'overview offline' });
			return;
		}
		await json(route, 200, options.overview);
	});
	await page.route('**/v1/nodes', async (route) => {
		if (state.offline) {
			await json(route, 503, { message: 'nodes offline' });
			return;
		}
		await json(route, 200, options.nodes);
	});
	await page.route('**/v1/vms', async (route) => {
		if (state.offline) {
			await json(route, 503, { message: 'vms offline' });
			return;
		}
		await json(route, 200, options.vms);
	});
	await page.route('**/v1/monitoring/health', async (route) => {
		await json(route, 200, options.health ?? monitoringHealth());
	});
	await page.route('**/v1/monitoring/alerts', async (route) => {
		if (options.incidentRequests) options.incidentRequests.count += 1;
		const incidents = options.incidents ?? [];
		await json(route, 200, {
			incidents,
			total: options.incidentsTotal ?? incidents.length
		});
	});
	await page.route(/\/v1\/tasks(\?.*)?$/, async (route) => {
		await json(route, 200, {
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		});
	});
}

async function expectNoPageOverflow(page: Page, label: string) {
	const metrics = await page.evaluate(() => ({
		docScroll: document.documentElement.scrollWidth,
		docClient: document.documentElement.clientWidth,
		bodyScroll: document.body.scrollWidth,
		windowWidth: window.innerWidth
	}));
	expect(
		metrics.docScroll,
		`${label}: document scrollWidth ${metrics.docScroll} exceeded clientWidth ${metrics.docClient}`
	).toBeLessThanOrEqual(metrics.docClient + 1);
	expect(
		metrics.bodyScroll,
		`${label}: body scrollWidth ${metrics.bodyScroll} exceeded viewport ${metrics.windowWidth}`
	).toBeLessThanOrEqual(metrics.windowWidth + 1);
}

async function expectNoAxeViolations(page: Page, label: string) {
	const results = await new AxeBuilder({ page })
		.options({
			runOnly: {
				type: 'tag',
				values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']
			},
			rules: {
				'target-size': { enabled: true }
			}
		})
		.analyze();
	const violations = results.violations.map((violation) => ({
		id: violation.id,
		impact: violation.impact,
		help: violation.help,
		targets: violation.nodes.map((node) => node.target.join(' '))
	}));
	expect(violations, `Axe violations for ${label}:\n${JSON.stringify(violations, null, 2)}`).toEqual(
		[]
	);
}

async function expectResponsiveAndAccessible(page: Page, label: string) {
	for (const viewport of [
		{ width: 1440, height: 900 },
		{ width: 1024, height: 768 }
	]) {
		await page.setViewportSize(viewport);
		await expectNoPageOverflow(page, `${label} at ${viewport.width}px`);
		await expectNoAxeViolations(page, `${label} at ${viewport.width}px`);
	}
}

async function panelHeadingY(page: Page, name: string): Promise<number> {
	const box = await page.getByRole('heading', { name, exact: true }).boundingBox();
	expect(box, `heading ${name} should be visible`).not.toBeNull();
	return box!.y;
}

test.describe('UX13 actionable fleet triage', () => {
	test('healthy overview shows provenance, allocation truth, and optional topology in triage order', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		await installFixtures(page, {
			overview: makeOverview(),
			nodes: healthyNodes,
			vms: healthyVms
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect(page.getByRole('heading', { name: 'Needs attention', exact: true })).toBeVisible();
		await expect(page.getByTestId('attention-list')).toContainText('No alerts reported.');
		await expect(page.getByTestId('attention-list')).toContainText('No alerts need attention.');
		await expect(page.getByRole('heading', { name: 'Summary', exact: true })).toBeVisible();
		await expect(
			page.getByRole('heading', { name: 'Capacity & allocation', exact: true })
		).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Monitoring health', exact: true })).toBeVisible();

		const attentionY = await panelHeadingY(page, 'Needs attention');
		const activeY = await panelHeadingY(page, 'Active changes');
		const summaryY = await panelHeadingY(page, 'Summary');
		const capacityY = await panelHeadingY(page, 'Capacity & allocation');
		const topologyY = await panelHeadingY(page, 'Topology');
		expect(attentionY).toBeLessThan(activeY);
		expect(activeY).toBeLessThan(Math.min(summaryY, capacityY));
		expect(Math.max(summaryY, capacityY)).toBeLessThan(topologyY);

		const hostsMetric = page.getByTestId('overview-metric-hosts');
		await expect(hostsMetric).toContainText('Global');
		await expect(hostsMetric).toContainText('Source: overview API');
		const observedMetric = page.getByTestId('overview-metric-observed-running');
		await expect(observedMetric).toContainText('Observed');
		await expect(observedMetric).toContainText('of 2 instances');
		await expect(observedMetric).toContainText('Agent-reported runtime observation');
		const desiredMetric = page.getByTestId('overview-metric-desired-running');
		await expect(desiredMetric).toContainText('Desired');
		await expect(desiredMetric).toContainText('not an observation');
		await expect(page.getByTestId('overview-metric-unobserved')).toContainText(
			'All instances have an observation'
		);

		await expect(page.getByTestId('active-changes-meta')).toContainText(
			'Global fleet count: 0 active tasks'
		);
		await expect(page.getByTestId('active-changes-meta')).toContainText(
			'Showing 0 of 0 recent operations'
		);

		const cpuCard = page.getByTestId('capacity-card-cpu-allocation');
		await expect(cpuCard).toContainText('4 / 16 threads');
		await expect(cpuCard).toContainText('committed / total threads');
		await expect(cpuCard).toContainText('Sample age:');
		await expect(cpuCard).toContainText(
			'Source: Node placement projection (control-plane reported allocation)'
		);
		await expect(cpuCard).toContainText('Committed allocation, not live utilization');
		await expect(cpuCard).toContainText(
			'Live utilization telemetry: not reported by the overview contract.'
		);
		const memoryCard = page.getByTestId('capacity-card-memory-allocation');
		await expect(memoryCard).toContainText('32.0 GiB / 64.0 GiB');
		await expect(memoryCard).toContainText('committed / total memory');

		// Topology remains an optional investigation surface, collapsed by default.
		await expect(page.getByRole('application', { name: 'Interactive topology' })).toHaveCount(0);
		await page.getByRole('button', { name: 'Expand topology' }).click();
		await expect(page.getByRole('application', { name: 'Interactive topology' })).toBeVisible();
		await expectResponsiveAndAccessible(page, 'healthy overview');
	});

	test('empty overview is explicit and does not invent capacity or incident data', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		await installFixtures(page, {
			overview: emptyOverview(),
			nodes: EMPTY_LIST,
			vms: EMPTY_LIST,
			incidentRequests
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect(page.getByText('No resources yet', { exact: true })).toBeVisible();
		await expect(page.getByText('No clouds or hosts have been reported yet.')).toBeVisible();
		await expect(page.getByTestId('capacity-panel')).toHaveCount(0);
		await expect(page.getByTestId('overview-metric-hosts')).toHaveCount(0);
		await expect(page.getByRole('application', { name: 'Interactive topology' })).toHaveCount(0);
		await expect(page.getByText('Host CPU usage')).toHaveCount(0);
		await expect(page.getByText('Host memory usage')).toHaveCount(0);
		expect(incidentRequests.count).toBe(0);
		await expectResponsiveAndAccessible(page, 'empty overview');
	});

	test('degraded live updates and stale refresh are immediately actionable on the overview', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'error');
		await loginAsAdmin(page);
		const state = { offline: false };
		await installFixtures(page, {
			overview: makeOverview(),
			nodes: healthyNodes,
			vms: healthyVms,
			state
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect(page.getByTestId('update-live-status')).toContainText(
			'Live updates unavailable/polling'
		);
		const liveItem = page
			.locator('[data-testid="attention-item"][data-kind="freshness"]')
			.filter({ hasText: 'Live updates degraded' });
		await expect(liveItem).toBeVisible();
		await expect(liveItem).toContainText(
			'Live updates are unavailable; falling back to task polling'
		);
		await expect(liveItem.getByRole('link', { name: 'Review tasks' })).toHaveAttribute(
			'href',
			'/tasks'
		);
		await expect(liveItem.getByRole('link', { name: 'Review failed tasks' })).toHaveAttribute(
			'href',
			'/tasks?status=failed'
		);

		state.offline = true;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(page.getByTestId('update-stale')).toBeVisible();
		const staleItem = page
			.locator('[data-testid="attention-item"][data-kind="freshness"]')
			.filter({ hasText: 'Data may be stale — refresh unavailable' });
		await expect(staleItem).toBeVisible();
		await expect(staleItem).toContainText('Host observations may be outdated');
		await expect(staleItem.getByRole('link', { name: 'Review hosts' })).toHaveAttribute(
			'href',
			'/nodes'
		);
		await expect(staleItem.getByRole('link', { name: 'Review instances' })).toHaveAttribute(
			'href',
			'/vms'
		);
		// UX07 top-bar/freshness affordances remain present alongside triage.
		await expect(page.getByTestId('update-last-observed')).toContainText('Last observed:');
		await expect(page.getByTestId('monitoring-stale')).toHaveCount(0);
		await expectResponsiveAndAccessible(page, 'stale degraded overview');
	});

	test('incident-heavy overview groups duplicates, keeps independent incidents, and links every action', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);

		const incidentHeavyOverview = makeOverview({
			nodes_total: 2,
			nodes_degraded: 1,
			vms_total: 6,
			vms_desired_running: 4,
			vms_observed_running: 3,
			vms_observed_known: 4,
			vms_observed_unknown: 2,
			active_tasks: 2,
			unresolved_alerts: 3,
			recent_tasks: [
				{
					task_id: 'task-failed',
					status: 'Failed',
					summary: 'Create failed for vm-1',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					operation: 'Create',
					started_unix_ms: Date.now() - 60_000,
					error_code: 'PLACEMENT_FAILED',
					error_message: 'No schedulable host with available capacity'
				},
				{
					task_id: 'task-running',
					status: 'Running',
					summary: 'Restart vm-2',
					resource_kind: 'vm',
					resource_id: 'vm-2',
					operation: 'Restart',
					started_unix_ms: Date.now() - 20_000,
					error_code: null,
					error_message: null
				}
			]
		});
		const hotNode = makeNode('node-hot', 'hv-hot', {
			schedulable: true,
			derived_health: 'degraded',
			evidence_age_seconds: 125,
			inventory_age_seconds: 10,
			cpu_threads: 10,
			cpu_committed: 9,
			cpu_free: 1,
			memory_bytes: 20 * GiB,
			memory_committed: 17 * GiB,
			memory_free: 3 * GiB
		});
		const missingNode = makeNode('node-missing', 'hv-missing', null);
		const nodes = {
			items: [hotNode, missingNode],
			page: { page: 1, page_size: 100, total_items: 2 },
			filters: { applied: {} }
		};
		const vms = {
			items: [
				makeVm('vm-1', 'web-01', 'node-hot', {
					desired_power_state: 'Running',
					observed_power_state: null,
					power_state_source: 'unknown',
					health: 'unknown'
				}),
				makeVm('vm-2', 'db-01', 'node-hot')
			],
			page: { page: 1, page_size: 100, total_items: 2 },
			filters: { applied: {} }
		};
		const incidents = [
			makeIncident({ alert_id: 'alert-cpu-1' }),
			makeIncident({
				alert_id: 'alert-cpu-2',
				severity: 'warning',
				last_observed: '9 / 10 threads committed (90.0%) repeated'
			}),
			makeIncident({
				alert_id: 'alert-mem-1',
				dedup_key: 'vm-memory:vm-1',
				severity: 'warning',
				target_kind: 'vm',
				target_id: 'vm-1',
				node_id: 'node-hot',
				rule_id: 'rule-vm-memory',
				message: 'Instance memory pressure',
				last_observed: '3.6 GiB / 4 GiB guest memory allocated'
			})
		];
		await installFixtures(page, {
			overview: incidentHeavyOverview,
			nodes,
			vms,
			incidents,
			incidentsTotal: 3
		});
		await page.goto('/');
		await waitForHydration(page);

		const attentionSection = page
			.getByRole('heading', { name: 'Needs attention', exact: true })
			.locator('xpath=ancestor::section[1]');
		await expect(attentionSection).toContainText('5 items');

		const kinds = await attentionSection
			.locator('[data-testid="attention-item"]')
			.evaluateAll((elements) => elements.map((element) => element.getAttribute('data-kind')));
		expect(kinds[0]).toBe('failed-operation');
		expect(kinds.filter((kind) => kind === 'incident')).toHaveLength(2);
		expect(kinds.filter((kind) => kind === 'capacity')).toHaveLength(2);

		const failed = attentionSection.locator(
			'[data-testid="attention-item"][data-kind="failed-operation"]'
		);
		await expect(failed).toContainText('Create failed');
		await expect(failed).toContainText('No schedulable host with available capacity');
		await expect(failed).toContainText('Cause PLACEMENT_FAILED');
		await expect(failed.getByRole('link', { name: 'Open instance vm-1' })).toHaveAttribute(
			'href',
			'/vms/vm-1'
		);
		await expect(failed.getByRole('link', { name: 'View task detail' })).toHaveAttribute(
			'href',
			'/tasks/task-failed'
		);
		await expect(failed.getByRole('link', { name: 'Review failed tasks' })).toHaveAttribute(
			'href',
			'/tasks?status=failed'
		);

		const groupedIncident = attentionSection
			.locator('[data-testid="attention-item"][data-kind="incident"]')
			.filter({ hasText: 'Node CPU allocation saturated' });
		await expect(groupedIncident).toContainText('2 duplicate signals grouped');
		await expect(groupedIncident).toContainText('Target node/node-hot');
		await expect(groupedIncident.getByRole('link', { name: 'Open host node-hot' })).toHaveAttribute(
			'href',
			'/nodes/node-hot'
		);
		await expect(groupedIncident.getByRole('link', { name: 'Open incidents' })).toHaveAttribute(
			'href',
			'/alerts?tab=incidents'
		);
		await expect(
			groupedIncident.getByRole('link', { name: 'Investigate monitoring' })
		).toHaveAttribute('href', '/nodes/node-hot?tab=monitoring');

		const independentIncident = attentionSection
			.locator('[data-testid="attention-item"][data-kind="incident"]')
			.filter({ hasText: 'Instance memory pressure' });
		await expect(independentIncident).toBeVisible();
		await expect(independentIncident).not.toContainText('duplicate signals grouped');
		await expect(independentIncident).toContainText('Target vm/vm-1');
		await expect(
			independentIncident.getByRole('link', { name: 'Open instance vm-1' })
		).toHaveAttribute('href', '/vms/vm-1');
		await expect(
			independentIncident.getByRole('link', { name: 'Open incidents' })
		).toHaveAttribute('href', '/alerts?tab=incidents');
		await expect(
			independentIncident.getByRole('link', { name: 'Investigate monitoring' })
		).toHaveAttribute('href', '/vms/vm-1?tab=metrics');

		const criticalCapacity = attentionSection
			.locator('[data-testid="attention-item"][data-kind="capacity"]')
			.filter({ hasText: 'hv-hot cpu allocation at 90.0%' });
		await expect(criticalCapacity).toContainText('Sample age: 2m ago');
		await expect(criticalCapacity).toContainText('Source: node placement projection');
		await expect(criticalCapacity.getByRole('link', { name: 'Open host node-hot' })).toHaveAttribute(
			'href',
			'/nodes/node-hot'
		);
		await expect(
			criticalCapacity.getByRole('link', { name: 'Inspect host monitoring' })
		).toHaveAttribute('href', '/nodes/node-hot?tab=monitoring');
		await expect(
			attentionSection
				.locator('[data-testid="attention-item"][data-kind="capacity"]')
				.filter({ hasText: 'hv-hot memory allocation at 85.0%' })
		).toBeVisible();

		const cpuCard = page.getByTestId('capacity-card-cpu-allocation');
		await expect(cpuCard).toContainText('9 / 10 threads');
		await expect(cpuCard).toContainText('90.0% committed · critical');
		await expect(cpuCard).toContainText('Sample age: 2m ago');
		const memoryCard = page.getByTestId('capacity-card-memory-allocation');
		await expect(memoryCard).toContainText('17.0 GiB / 20.0 GiB');
		await expect(memoryCard).toContainText('85.0% committed · warning');
		await expect(page.getByTestId('capacity-panel')).toContainText(
			'Missing telemetry: 1 host did not supply placement capacity for one or more resources.'
		);
		await expect(page.getByTestId('capacity-panel')).toContainText(
			'Live utilization telemetry: not reported by the overview contract.'
		);
		await expect(page.getByTestId('overview-metric-observed-running')).toContainText(
			'2 without an observation'
		);
		await expect(page.getByTestId('overview-metric-unobserved')).toContainText(
			'Missing telemetry: no agent observation reported'
		);

		await expectResponsiveAndAccessible(page, 'incident-heavy overview');
		await expect(attentionSection).toBeVisible();
	});

	test('customization persists while critical indicators stay visible', async ({ page }) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);

		const hotNode = makeNode('node-hot', 'hv-hot', {
			schedulable: true,
			derived_health: 'degraded',
			evidence_age_seconds: 10,
			inventory_age_seconds: 10,
			cpu_threads: 10,
			cpu_committed: 9,
			cpu_free: 1,
			memory_bytes: 20 * GiB,
			memory_committed: 17 * GiB,
			memory_free: 3 * GiB
		});
		await installFixtures(page, {
			overview: makeOverview({
				nodes_total: 1,
				nodes_degraded: 1,
				active_tasks: 1,
				unresolved_alerts: 2,
				recent_tasks: [
					{
						task_id: 'task-failed',
						status: 'Failed',
						summary: 'Create failed for vm-1',
						resource_kind: 'vm',
						resource_id: 'vm-1',
						operation: 'Create',
						started_unix_ms: Date.now() - 30_000,
						error_code: 'PLACEMENT_FAILED',
						error_message: 'No schedulable host with available capacity'
					}
				]
			}),
			nodes: {
				items: [hotNode],
				page: { page: 1, page_size: 100, total_items: 1 },
				filters: { applied: {} }
			},
			vms: {
				items: [makeVm('vm-1', 'web-01', 'node-hot')],
				page: { page: 1, page_size: 100, total_items: 1 },
				filters: { applied: {} }
			},
			incidents: [
				makeIncident({ alert_id: 'alert-cpu-1' }),
				makeIncident({
					alert_id: 'alert-mem-1',
					dedup_key: 'vm-memory:vm-1',
					severity: 'warning',
					target_kind: 'vm',
					target_id: 'vm-1',
					message: 'Instance memory pressure'
				})
			]
		});
		await page.goto('/');
		await waitForHydration(page);
		await expect(page.getByText('Instance memory pressure', { exact: true })).toBeVisible();

		const panelBar = page.getByRole('group', { name: 'Dashboard panel visibility' });
		const attentionToggle = panelBar.getByRole('button', { name: 'Needs attention' });
		const pinned = page.getByTestId('pinned-criticals');
		await expect(attentionToggle).toHaveAttribute('aria-pressed', 'true');
		await expect(pinned).toHaveCount(0);

		await page
			.getByRole('button', { name: 'Remove alerts needing attention from dashboard' })
			.click();
		await expect(attentionToggle).toHaveAttribute('aria-pressed', 'false');
		await expect(page.getByRole('heading', { name: 'Needs attention', exact: true })).toHaveCount(0);
		await expect(pinned).toBeVisible();
		await expect(pinned).toContainText(
			'Critical indicators remain visible while the attention panel is hidden.'
		);
		await expect(pinned.locator('[data-testid="attention-item"][data-kind="failed-operation"]')).toHaveCount(1);
		await expect(pinned.locator('[data-testid="attention-item"][data-kind="incident"]')).toHaveCount(2);
		await expect(pinned.locator('[data-testid="attention-item"][data-kind="capacity"]')).toHaveCount(1);
		await expect(pinned).toContainText('hv-hot cpu allocation at 90.0%');
		await expect(pinned).not.toContainText('hv-hot memory allocation at 85.0%');

		await page.reload();
		await waitForHydration(page);
		await expect(attentionToggle).toHaveAttribute('aria-pressed', 'false');
		const reloadedPinned = page.getByTestId('pinned-criticals');
		await expect(reloadedPinned).toBeVisible();
		await expect(
			reloadedPinned.locator('[data-testid="attention-item"][data-kind="incident"]')
		).toHaveCount(2);
		await expect(
			reloadedPinned.locator('[data-testid="attention-item"][data-kind="capacity"]')
		).toHaveCount(1);

		await attentionToggle.click();
		await expect(attentionToggle).toHaveAttribute('aria-pressed', 'true');
		await page.getByRole('button', { name: 'Minimize alerts needing attention' }).click();
		await expect(reloadedPinned).toBeVisible();
		await expect(reloadedPinned).toContainText(
			'Critical indicators remain visible while the attention panel is minimized.'
		);
		await page.reload();
		await waitForHydration(page);
		await expect(
			page.getByRole('button', { name: 'Expand alerts needing attention' })
		).toBeVisible();
		await expect(page.getByTestId('pinned-criticals')).toBeVisible();
		await expectResponsiveAndAccessible(page, 'customized overview');
	});
});
