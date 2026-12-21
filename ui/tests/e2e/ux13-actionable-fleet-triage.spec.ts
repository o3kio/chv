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

function makeTask(
	taskId: string,
	status: string,
	overrides: Record<string, unknown> = {}
) {
	return {
		task_id: taskId,
		status,
		operation: 'StartVm',
		summary: 'Start instance',
		resource_kind: 'vm',
		resource_id: 'vm-1',
		actor: 'admin',
		started_unix_ms: Date.now() - 60_000,
		finished_unix_ms: Date.now() - 30_000,
		error_code: status === 'Succeeded' ? null : 'PLACEMENT_FAILED',
		error_message: status === 'Succeeded' ? null : 'No schedulable host',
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
	nodes?: unknown;
	nodesHandler?: (
		body: { page?: number; page_size?: number },
		call: number
	) => Promise<{ status?: number; body: unknown }> | { status?: number; body: unknown };
	nodeRequests?: number[];
	vms: unknown;
	incidents?: Record<string, unknown>[];
	incidentsTotal?: number;
	health?: Record<string, unknown>;
	state?: { offline: boolean };
	incidentRequests?: { count: number };
	incidentHandler?: (
		call: number
	) => Promise<{ status?: number; body: unknown }> | { status?: number; body: unknown };
	taskRequests?: Array<Record<string, unknown>>;
	taskResponses?: Record<
		string,
		{ status?: number; items?: unknown[]; total_items?: number; body?: unknown }
	>;
	tasksDefault?: { status?: number; items?: unknown[]; total_items?: number; body?: unknown };
	taskHandler?: (args: {
		status?: string;
		body: Record<string, any>;
		call: number;
	}) =>
		| Promise<{ status?: number; body: unknown }>
		| { status?: number; body: unknown };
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
		let body: { page?: number; page_size?: number } = {};
		try {
			body = route.request().postDataJSON() ?? {};
		} catch {
			body = {};
		}
		if (options.nodeRequests) options.nodeRequests.push(body.page ?? 1);
		if (options.nodesHandler) {
			const result = await options.nodesHandler(body, options.nodeRequests?.length ?? 1);
			await json(route, result.status ?? 200, result.body);
			return;
		}
		await json(route, 200, options.nodes ?? EMPTY_LIST);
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
		const call = options.incidentRequests?.count ?? 1;
		if (options.incidentHandler) {
			const result = await options.incidentHandler(call);
			await json(route, result.status ?? 200, result.body);
			return;
		}
		const incidents = options.incidents ?? [];
		await json(route, 200, {
			incidents,
			total: options.incidentsTotal ?? incidents.length
		});
	});
	await page.route(/\/v1\/tasks(\?.*)?$/, async (route) => {
		let body: Record<string, any> = {};
		try {
			body = route.request().postDataJSON() ?? {};
		} catch {
			body = {};
		}
		options.taskRequests?.push(body);
		const filters = (body.filters ?? {}) as Record<string, unknown>;
		const statusKey = typeof filters.status === 'string' ? filters.status : undefined;
		if (options.taskHandler) {
			const result = await options.taskHandler({
				status: statusKey,
				body,
				call: options.taskRequests?.length ?? 1
			});
			await json(route, result.status ?? 200, result.body);
			return;
		}
		const config =
			(statusKey ? options.taskResponses?.[statusKey] : undefined) ?? options.tasksDefault;
		if (config) {
			if (config.body !== undefined) {
				await json(route, config.status ?? 200, config.body);
				return;
			}
			if (config.status && config.status !== 200) {
				await json(route, config.status, { message: 'tasks unavailable' });
				return;
			}
			const items = config.items ?? [];
			await json(route, 200, {
				items,
				page: {
					page: typeof body.page === 'number' ? body.page : 1,
					page_size: typeof body.page_size === 'number' ? body.page_size : 50,
					total_items: config.total_items ?? items.length
				},
				filters: { applied: statusKey ? { status: statusKey } : {} }
			});
			return;
		}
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
		// Incidents are still checked even when the overview reports no alerts.
		await expect.poll(() => incidentRequests.count).toBe(1);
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

	test('host inventory pagination includes a page-2 hotspot and keeps global scope truthful', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const page1Nodes = Array.from({ length: 100 }, (_, index) =>
			makeNode(`node-${index + 1}`, `hv-${String(index + 1).padStart(3, '0')}`, {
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
			})
		);
		const page2Hotspot = makeNode('node-101', 'hv-101', {
			schedulable: true,
			derived_health: 'degraded',
			evidence_age_seconds: 0,
			inventory_age_seconds: 0,
			cpu_threads: 10,
			cpu_committed: 9,
			cpu_free: 1,
			memory_bytes: 20 * GiB,
			memory_committed: 17 * GiB,
			memory_free: 3 * GiB
		});
		const nodeRequests: number[] = [];
		await installFixtures(page, {
			overview: makeOverview({ nodes_total: 101 }),
			nodes: healthyNodes,
			nodeRequests,
			nodesHandler: (body) =>
				body.page === 1
					? {
							body: {
								items: page1Nodes,
								page: { page: 1, page_size: 100, total_items: 101 },
								filters: { applied: {} }
							}
						}
					: {
							body: {
								items: [page2Hotspot],
								page: { page: 2, page_size: 100, total_items: 101 },
								filters: { applied: {} }
							}
						},
			vms: EMPTY_LIST
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => nodeRequests).toEqual([1, 2]);
		await expect(page.getByTestId('capacity-panel')).toContainText(
			'Global fleet allocation · 101 of 101 hosts reporting capacity'
		);
		await expect(page.getByTestId('capacity-card-cpu-allocation')).toContainText(
			'409 / 1,610 threads'
		);
		await expect(page.getByTestId('capacity-card-memory-allocation')).toContainText(
			'3.1 TiB / 6.3 TiB'
		);
		await expect(page.getByTestId('attention-list')).toContainText(
			'hv-101 cpu allocation at 90.0%'
		);
		const summarySection = page
			.getByRole('heading', { name: 'Summary', exact: true })
			.locator('xpath=ancestor::section[1]');
		await expect(summarySection).toContainText('101 hosts');
		await expect(summarySection).toContainText('Host observations are fresh');
	});

	test('zero-alert overview still fetches and displays a pending monitoring incident', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		await installFixtures(page, {
			overview: makeOverview({ unresolved_alerts: 0, alerts: [] }),
			nodes: healthyNodes,
			vms: healthyVms,
			incidentRequests,
			incidents: [
				makeIncident({
					alert_id: 'alert-pending-1',
					status: 'pending',
					dedup_key: 'node-cpu-pending:node-1',
					target_id: 'node-1',
					node_id: 'node-1',
					message: 'Pending CPU pressure awaiting confirmation'
				})
			]
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => incidentRequests.count).toBe(1);
		await expect(page.getByTestId('attention-list')).toContainText(
			'Pending CPU pressure awaiting confirmation'
		);
		await expect(page.getByTestId('attention-list')).toContainText('Status pending');
		await expect(page.getByTestId('attention-list')).not.toContainText('No alerts reported.');
	});

	test('overview alert fallback discloses omitted rows when incident details fail', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		const alerts = Array.from({ length: 5 }, (_, index) => ({
			summary: `Fallback incident ${index + 1}`,
			scope: `node-${index + 1}`,
			severity: 'warning' as const
		}));
		await installFixtures(page, {
			overview: makeOverview({ unresolved_alerts: 8, alerts }),
			nodes: healthyNodes,
			vms: healthyVms,
			incidentRequests,
			incidentHandler: () => ({
				status: 503,
				body: { message: 'monitoring incident query unavailable' }
			})
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => incidentRequests.count).toBe(1);
		const incidentItems = page.locator(
			'[data-testid="attention-item"][data-kind="incident"]'
		);
		await expect(incidentItems).toHaveCount(5);
		for (const item of await incidentItems.all()) {
			await expect(item).toContainText('Showing 5 of 8 unresolved alerts');
			await expect(item).toContainText('3 not included in overview alert rows');
		}
		await expect(page.getByTestId('incident-status')).toContainText(
			'Incident details could not be loaded; overview alert summary is shown instead.'
		);
		await expect(page.getByTestId('incident-status')).toHaveAttribute('role', 'status');
	});

	test('overview fallback grouping discloses an omitted third unresolved alert', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		await installFixtures(page, {
			overview: makeOverview({
				unresolved_alerts: 3,
				alerts: [
					{ summary: 'Host unreachable', scope: 'node-1', severity: 'critical' },
					{ summary: 'Host unreachable', scope: 'node-1', severity: 'critical' }
				]
			}),
			nodes: healthyNodes,
			vms: healthyVms,
			incidentHandler: () => ({
				status: 503,
				body: { message: 'monitoring incident query unavailable' }
			})
		});
		await page.goto('/');
		await waitForHydration(page);

		const incidentItems = page.locator(
			'[data-testid="attention-item"][data-kind="incident"]'
		);
		await expect(incidentItems).toHaveCount(1);
		await expect(incidentItems.first()).toContainText('2 duplicate signals grouped');
		await expect(incidentItems.first()).toContainText('Showing 2 of 3 unresolved alerts');
		await expect(incidentItems.first()).toContainText(
			'1 not included in overview alert rows'
		);
	});

	test('incident refresh failure after success retains rows and marks stale status', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		await installFixtures(page, {
			overview: makeOverview({ unresolved_alerts: 1 }),
			nodes: healthyNodes,
			vms: healthyVms,
			incidentRequests,
			incidentHandler: (call) =>
				call === 1
					? {
							body: {
								incidents: [
									makeIncident({
										alert_id: 'alert-retained',
										message: 'Retained CPU pressure incident'
									})
								],
								total: 1
							}
						}
					: {
							status: 503,
							body: { message: 'monitoring incident query unavailable' }
						}
		});
		await page.goto('/');
		await waitForHydration(page);
		await expect(page.getByTestId('attention-list')).toContainText(
			'Retained CPU pressure incident'
		);
		await expect(page.getByTestId('incident-status')).toHaveCount(0);

		await page.getByTestId('refresh-data').click();
		await expect.poll(() => incidentRequests.count).toBeGreaterThanOrEqual(2);
		await expect(page.getByTestId('attention-list')).toContainText(
			'Retained CPU pressure incident'
		);
		await expect(page.getByTestId('attention-list')).toContainText(
			'Stale: incident refresh failed; showing last successful incident details'
		);
		await expect(page.getByTestId('incident-status')).toContainText(
			'Incident refresh failed; showing last successfully loaded incident details (stale).'
		);
		await expect(page.getByTestId('incident-status')).toHaveAttribute('role', 'status');
	});

	test('separate task queries surface older failures with status-appropriate review links', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const taskRequests: Array<Record<string, unknown>> = [];
		const recentSucceeded = Array.from({ length: 5 }, (_, index) =>
			makeTask(`new-${index}`, 'Succeeded', {
				summary: 'Completed recent task',
				operation: 'StartVm',
				resource_id: 'vm-1',
				started_unix_ms: Date.now() - 1000 + index
			})
		);
		await installFixtures(page, {
			overview: makeOverview({ recent_tasks: recentSucceeded }),
			nodes: healthyNodes,
			vms: healthyVms,
			taskRequests,
			taskResponses: {
				failed: {
					items: [
						makeTask('task-old-failed', 'Failed', {
							operation: 'CreateVm',
							summary: 'Old failed create',
							resource_id: 'vm-old'
						})
					],
					total_items: 137
				},
				rejected: {
					items: [
						makeTask('task-rejected', 'Rejected', {
							operation: 'ResizeVm',
							summary: 'Rejected resize',
							resource_id: 'vm-old'
						})
					],
					total_items: 5
				},
				conflict: {
					items: [
						makeTask('task-conflict', 'Conflict', {
							operation: 'MigrateVm',
							summary: 'Conflicting migration',
							resource_id: 'vm-old'
						})
					],
					total_items: 4
				}
			}
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect
			.poll(() =>
				taskRequests
					.map((request) => (request.filters as Record<string, unknown> | undefined)?.status)
					.filter((status) => typeof status === 'string')
			)
			.toEqual(expect.arrayContaining(['failed', 'rejected', 'conflict']));
		const failed = page
			.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
			.filter({ hasText: 'Task task-old-failed' });
		const rejected = page
			.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
			.filter({ hasText: 'Task task-rejected' });
		const conflict = page
			.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
			.filter({ hasText: 'Task task-conflict' });
		await expect(failed).toContainText('Showing 3 of 146 failed/rejected/conflict tasks');
		await expect(failed.getByRole('link', { name: 'View task detail' })).toHaveAttribute(
			'href',
			'/tasks/task-old-failed'
		);
		await expect(failed.getByRole('link', { name: 'Review failed tasks' })).toHaveAttribute(
			'href',
			'/tasks?status=failed'
		);
		await expect(rejected.getByRole('link', { name: 'Review failed tasks' })).toHaveAttribute(
			'href',
			'/tasks?status=rejected'
		);
		await expect(conflict.getByRole('link', { name: 'Review failed tasks' })).toHaveAttribute(
			'href',
			'/tasks?status=conflict'
		);
		await expect(
			page.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
		).toHaveCount(3);
	});

	test('monitoring incidents and operational overview alerts merge without double rendering', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		await installFixtures(page, {
			overview: makeOverview({
				unresolved_alerts: 3,
				alerts: [
					{
						alert_id: 'alert-cpu-1',
						summary: 'Node CPU allocation saturated',
						scope: 'Cluster',
						severity: 'critical',
						source: 'monitoring',
						target_kind: 'node',
						target_id: 'node-1'
					},
					{
						alert_id: 'op-cert-1',
						summary: 'Certificate expires in 2 days',
						scope: 'Cluster',
						severity: 'warning',
						source: 'operational',
						target_kind: 'node',
						target_id: 'node-1'
					}
				]
			}),
			nodes: healthyNodes,
			vms: healthyVms,
			incidentRequests,
			incidents: [
				makeIncident({
					alert_id: 'alert-cpu-1',
					message: 'Node CPU allocation saturated',
					target_kind: 'node',
					target_id: 'node-1',
					node_id: 'node-1'
				})
			]
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => incidentRequests.count).toBe(1);
		const monitoring = page
			.locator('[data-testid="attention-item"][data-kind="incident"]')
			.filter({ hasText: 'Node CPU allocation saturated' });
		await expect(monitoring).toHaveCount(1);
		await expect(monitoring).toContainText('Source: monitoring incidents API');

		const operational = page.locator(
			'[data-testid="attention-item"][data-kind="operational-alert"]'
		);
		await expect(operational).toHaveCount(1);
		await expect(operational).toContainText('Certificate expires in 2 days');
		await expect(operational).toContainText('Source: operational alert');
		await expect(operational).toContainText('Showing 2 overview alert rows of 3 unresolved alerts');
		await expect(operational).toContainText('1 matched monitoring incident');
		await expect(operational).toContainText('1 not included in overview alert rows');
		await expect(operational.getByRole('link', { name: 'Open host node-1' })).toHaveAttribute(
			'href',
			'/nodes/node-1'
		);
		await expect(operational.getByRole('link', { name: 'Open alert center' })).toHaveAttribute(
			'href',
			'/alerts'
		);
		await expect(operational.getByRole('link', { name: 'Review events' })).toHaveAttribute(
			'href',
			'/events'
		);
		await expectResponsiveAndAccessible(page, 'merged operational alert');
	});

	test('distinct alert targets and legacy source-less overview alerts stay independent from monitoring incidents', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		await installFixtures(page, {
			overview: makeOverview({
				unresolved_alerts: 3,
				alerts: [
					{
						alert_id: 'alert-vm2',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'warning',
						source: 'monitoring',
						target_kind: 'vm',
						target_id: 'vm-2'
					},
					{
						summary: 'Legacy pressure',
						scope: 'Cluster',
						severity: 'warning'
					}
				]
			}),
			nodes: healthyNodes,
			vms: healthyVms,
			incidents: [
				makeIncident({
					alert_id: 'alert-vm1',
					dedup_key: 'vm-cpu:vm-1',
					severity: 'warning',
					target_kind: 'vm',
					target_id: 'vm-1',
					node_id: 'node-1',
					message: 'CPU pressure'
				})
			]
		});
		await page.goto('/');
		await waitForHydration(page);

		const incidentItems = page.locator(
			'[data-testid="attention-item"][data-kind="incident"]'
		);
		await expect(incidentItems).toHaveCount(3);
		const vm2 = incidentItems.filter({ hasText: 'Open instance vm-2' });
		await expect(vm2).toHaveCount(1);
		await expect(vm2).toContainText('Source: monitoring alert');
		await expect(vm2).toContainText('Showing 2 of 3 unresolved alerts');
		await expect(vm2).toContainText('1 not included in overview alert rows');
		await expect(vm2).not.toContainText('matched monitoring incident');
		await expect(incidentItems.filter({ hasText: 'Open instance vm-1' })).toHaveCount(1);
		const legacy = incidentItems.filter({ hasText: 'Legacy pressure' });
		await expect(legacy).toHaveCount(1);
		await expect(legacy).toContainText('source: overview alerts');
		await expect(legacy).not.toContainText('matched monitoring incident');
	});

	test('empty failure candidates still surface task lookup failure', async ({ page }) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const taskRequests: Array<Record<string, unknown>> = [];
		await installFixtures(page, {
			overview: makeOverview(),
			nodes: healthyNodes,
			vms: healthyVms,
			taskRequests,
			taskResponses: {
				failed: { status: 503, body: { message: 'failed query offline' } },
				rejected: { status: 503, body: { message: 'rejected query offline' } },
				conflict: { status: 503, body: { message: 'conflict query offline' } }
			}
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => taskRequests.length).toBeGreaterThanOrEqual(3);
		const lookup = page
			.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
			.filter({ hasText: 'Failed/rejected/conflict task lookup unavailable' });
		await expect(lookup).toHaveCount(1);
		await expect(lookup).toContainText('failed statuses: failed, rejected, conflict');
		await expect(lookup.getByRole('link', { name: 'Review failed tasks' })).toHaveAttribute(
			'href',
			'/tasks?status=failed'
		);
		await expect(page.getByTestId('incident-status')).toHaveCount(0);
	});

	test('partial failure keeps surviving status rows and discloses which status failed', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const taskRequests: Array<Record<string, unknown>> = [];
		await installFixtures(page, {
			overview: makeOverview(),
			nodes: healthyNodes,
			vms: healthyVms,
			taskRequests,
			taskResponses: {
				failed: { status: 503, body: { message: 'failed query offline' } },
				rejected: {
					items: [
						makeTask('task-rejected', 'Rejected', {
							operation: 'ResizeVm',
							summary: 'Rejected resize',
							resource_id: 'vm-1'
						})
					]
				},
				conflict: {
					items: [
						makeTask('task-conflict', 'Conflict', {
							operation: 'MigrateVm',
							summary: 'Conflicting migration',
							resource_id: 'vm-1'
						})
					]
				}
			}
		});
		await page.goto('/');
		await waitForHydration(page);
		await expect.poll(() => taskRequests.length).toBeGreaterThanOrEqual(3);
		const rejected = page
			.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
			.filter({ hasText: 'Task task-rejected' });
		const conflict = page
			.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
			.filter({ hasText: 'Task task-conflict' });
		await expect(rejected).toContainText('Partial failure: failed task query failed');
		await expect(rejected).toContainText('showing rows for other statuses');
		await expect(conflict).toContainText('Partial failure: failed task query failed');
		await expect(page.getByTestId('incident-status')).toHaveCount(0);
	});

	test('empty overview waits for pending incident and failure lookups before empty-state', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		let releaseIncidents!: () => void;
		let releaseTasks!: () => void;
		const incidentGate = new Promise<void>((resolve) => {
			releaseIncidents = resolve;
		});
		const taskGate = new Promise<void>((resolve) => {
			releaseTasks = resolve;
		});
		const incidentRequests = { count: 0 };
		const taskRequests: Array<Record<string, unknown>> = [];
		await installFixtures(page, {
			overview: emptyOverview(),
			nodes: EMPTY_LIST,
			vms: EMPTY_LIST,
			incidentRequests,
			incidentHandler: async () => {
				await incidentGate;
				return { body: { incidents: [], total: 0 } };
			},
			taskRequests,
			taskHandler: async () => {
				await taskGate;
				return {
					body: {
						items: [],
						page: { page: 1, page_size: 50, total_items: 0 },
						filters: { applied: {} }
					}
				};
			}
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => incidentRequests.count).toBeGreaterThanOrEqual(1);
		await expect.poll(() => taskRequests.length).toBeGreaterThanOrEqual(3);
		await expect(page.getByText('No resources yet', { exact: true })).toHaveCount(0);
		await expect(
			page
				.locator('[data-testid="attention-item"][data-kind="incident"]')
				.filter({ hasText: 'Loading incident details' })
		).toBeVisible();
		await expect(
			page
				.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
				.filter({ hasText: 'Loading failed/rejected/conflict tasks' })
		).toBeVisible();
		await expect(page.getByTestId('incident-status')).toContainText('Loading incident details.');
		await expect(page.getByTestId('incident-status')).not.toContainText(
			'overview alert summary'
		);

		releaseIncidents();
		releaseTasks();
		await expect(page.getByText('No resources yet', { exact: true })).toBeVisible();
		await expect(page.getByTestId('capacity-panel')).toHaveCount(0);
	});

	test('empty overview surfaces failed triage lookups instead of a quiet empty fleet', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		const taskRequests: Array<Record<string, unknown>> = [];
		await installFixtures(page, {
			overview: emptyOverview(),
			nodes: EMPTY_LIST,
			vms: EMPTY_LIST,
			incidentRequests,
			incidentHandler: () => ({
				status: 503,
				body: { message: 'monitoring incident query unavailable' }
			}),
			taskRequests,
			taskResponses: {
				failed: { status: 503, body: { message: 'failed query offline' } },
				rejected: { status: 503, body: { message: 'rejected query offline' } },
				conflict: { status: 503, body: { message: 'conflict query offline' } }
			}
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => incidentRequests.count).toBe(1);
		await expect.poll(() => taskRequests.length).toBeGreaterThanOrEqual(3);
		await expect(page.getByText('No resources yet', { exact: true })).toHaveCount(0);
		const incidentItem = page.locator('[data-testid="attention-item"][data-kind="incident"]');
		await expect(incidentItem).toHaveCount(1);
		await expect(incidentItem).toContainText('Incident details unavailable');
		await expect(incidentItem).toContainText(
			'Incident details could not be loaded and no overview alert summary is available.'
		);
		await expect(
			page
				.locator('[data-testid="attention-item"][data-kind="failed-operation"]')
				.filter({ hasText: 'Failed/rejected/conflict task lookup unavailable' })
		).toBeVisible();
		await expect(page.getByTestId('incident-status')).toContainText(
			'Incident details could not be loaded and no overview alert summary is available.'
		);
		await expect(page.getByTestId('incident-status')).not.toContainText(
			'overview alert summary is shown instead'
		);
	});

	test('zero-alert overview distinguishes initial incident failure from retained stale empty failure', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		const incidentRequests = { count: 0 };
		await installFixtures(page, {
			overview: makeOverview({ unresolved_alerts: 0, alerts: [] }),
			nodes: healthyNodes,
			vms: healthyVms,
			incidentRequests,
			incidentHandler: () => ({
				status: 503,
				body: { message: 'monitoring incident query unavailable' }
			})
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect.poll(() => incidentRequests.count).toBe(1);
		const failureItem = page.locator(
			'[data-testid="attention-item"][data-kind="incident"]'
		);
		await expect(failureItem).toHaveCount(1);
		await expect(failureItem).toContainText(
			'Incident details could not be loaded and no overview alert summary is available.'
		);
		await expect(page.getByTestId('incident-status')).toContainText(
			'Incident details could not be loaded and no overview alert summary is available.'
		);
		await expect(page.getByTestId('incident-status')).not.toContainText(
			'overview alert summary is shown instead'
		);

		// A prior successful empty incident acquisition followed by refresh
		// failure is disclosed as stale, still without inventing a summary.
		const staleIncidentRequests = { count: 0 };
		await page.unroute('**/v1/monitoring/alerts');
		await page.route('**/v1/monitoring/alerts', async (route) => {
			staleIncidentRequests.count += 1;
			if (staleIncidentRequests.count === 1) {
				await json(route, 200, { incidents: [], total: 0 });
				return;
			}
			await json(route, 503, { message: 'monitoring incident query unavailable' });
		});
		await page.goto('/');
		await waitForHydration(page);
		await expect.poll(() => staleIncidentRequests.count).toBe(1);
		await expect(page.getByTestId('incident-status')).toHaveCount(0);
		await page.getByTestId('refresh-data').click();
		await expect.poll(() => staleIncidentRequests.count).toBeGreaterThanOrEqual(2);
		const staleItem = page.locator('[data-testid="attention-item"][data-kind="incident"]');
		await expect(staleItem).toHaveCount(1);
		await expect(staleItem).toContainText('Incident details unavailable (stale)');
		await expect(staleItem).toContainText(
			'Incident details could not be refreshed and no overview alert summary is available (stale).'
		);
		await expect(page.getByTestId('incident-status')).toContainText(
			'Incident details could not be refreshed and no overview alert summary is available (stale).'
		);
	});

	test('dashboard treats RetryPending and AwaitingOperatorInput as active in changes and topology', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		await installFixtures(page, {
			overview: makeOverview({
				active_tasks: 2,
				recent_tasks: [
					makeTask('task-retry', 'RetryPending', {
						operation: 'StartVm',
						summary: 'Retry start',
						resource_id: 'vm-retry',
						started_unix_ms: Date.now() - 20_000
					}),
					makeTask('task-await', 'AwaitingOperatorInput', {
						operation: 'ResizeVm',
						summary: 'Awaiting operator input',
						resource_id: 'vm-await',
						started_unix_ms: Date.now() - 15_000
					}),
					makeTask('task-done', 'Succeeded', {
						operation: 'StartVm',
						summary: 'Completed start',
						resource_id: 'vm-done',
						started_unix_ms: Date.now() - 10_000
					})
				]
			}),
			nodes: healthyNodes,
			vms: {
				items: [
					makeVm('vm-retry', 'retry-vm', 'node-1'),
					makeVm('vm-await', 'await-vm', 'node-1'),
					makeVm('vm-done', 'done-vm', 'node-1')
				],
				page: { page: 1, page_size: 100, total_items: 3 },
				filters: { applied: {} }
			}
		});
		await page.goto('/');
		await waitForHydration(page);

		await expect(page.getByTestId('active-changes-meta')).toContainText(
			'Global fleet count: 2 active tasks'
		);
		await page.getByRole('button', { name: 'Expand topology' }).click();
		await expect(page.locator('.vm-group--highlighted')).toHaveCount(2);
	});

	test('tasks page active count includes RetryPending and AwaitingOperatorInput', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await installStreamControl(page, 'open');
		await loginAsAdmin(page);
		await installFixtures(page, {
			overview: makeOverview(),
			nodes: healthyNodes,
			vms: healthyVms,
			tasksDefault: {
				items: [
					makeTask('task-retry', 'RetryPending'),
					makeTask('task-await', 'AwaitingOperatorInput'),
					makeTask('task-done', 'Succeeded')
				],
				total_items: 3
			}
		});
		await page.goto('/tasks');
		await waitForHydration(page);

		await expect(
			page.locator('.compact-metric-card').filter({ hasText: 'Active (page)' })
		).toContainText('2');
		await expect(
			page.locator('.compact-metric-card').filter({ hasText: 'Awaiting input (page)' })
		).toContainText('1');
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

		await page.getByText('Customize overview').click();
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
		await page.getByText('Customize overview', { exact: true }).click();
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
