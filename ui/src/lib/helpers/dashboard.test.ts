import { describe, expect, it } from 'vitest';
import type { NodeWithResources } from '#lib/api/types.ts';
import type { Incident } from '#lib/bff/alerting.ts';
import {
	buildActiveChangesSummary,
	buildAttentionItems,
	buildCapacityOverview,
	buildFleetBriefing,
	buildIncidentStatusText,
	buildOverviewMetrics,
	classifyCapacityPressure,
	createOverview,
	dashboardPanelStorageKey,
	defaultPanelCollapsedState,
	defaultPanelState,
	failedTaskFilterHref,
	formatRecentTasks,
	getActiveTopologyResourceIds,
	hasOverviewAlertFallback,
	normalizePanelPreferences,
	selectCriticalPinItems
} from './dashboard.ts';

const overview = {
	...createOverview('ready'),
	nodes_total: 1,
	vms_total: 0
};

function node(overrides: Record<string, unknown> = {}): NodeWithResources {
	return {
		id: 'node-1',
		name: 'hv-01',
		hostname: 'hv-01',
		ip_address: '',
		status: 'online',
		is_local: false,
		resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
		...overrides
	} as NodeWithResources;
}

function hostNote(result: ReturnType<typeof buildFleetBriefing>): string {
	return result.find((item) => item.label === 'Host reporting')?.note ?? '';
}

describe('buildFleetBriefing observation freshness', () => {
	const receivedAt = 1_000_000;

	it('ages supplied observation ages forward across 15/30/45s boundaries', () => {
		const fresh = node({
			observation_age_seconds: 0,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 15_000))).toBe(
			'Host observations are fresh'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 15_001))).toContain(
			'aging observations'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 30_000))).toContain(
			'aging observations'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 30_001))).toContain(
			'stale observations'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 30_001))).not.toContain(
			'fresh'
		);

		const inventoryOnly = node({
			observation_age_seconds: null,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		expect(hostNote(buildFleetBriefing(overview, [inventoryOnly], [], receivedAt + 45_000))).toBe(
			'1 hosts have no observation age'
		);
		expect(hostNote(buildFleetBriefing(overview, [inventoryOnly], [], receivedAt + 45_001))).toBe(
			'1 hosts have stale observations'
		);
	});

	it('never claims fresh observations during acquisition stale/outage', () => {
		const fresh = node({
			observation_age_seconds: 0,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		const staleAging = node({
			observation_age_seconds: 16,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		const staleObservation = node({
			observation_age_seconds: 31,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});

		const freshOutage = hostNote(
			buildFleetBriefing(overview, [fresh], [], receivedAt, true)
		);
		expect(freshOutage).toBe('Host observations may be stale while refresh is unavailable');
		expect(freshOutage).not.toBe('Host observations are fresh');

		expect(hostNote(buildFleetBriefing(overview, [], [], receivedAt, true))).toBe(
			'Host observations unavailable while refresh is unavailable'
		);
		expect(hostNote(buildFleetBriefing(overview, [staleAging], [], receivedAt, true))).toBe(
			'1 hosts have aging observations while refresh is unavailable'
		);
		expect(hostNote(buildFleetBriefing(overview, [staleObservation], [], receivedAt, true))).toBe(
			'1 hosts have stale observations while refresh is unavailable'
		);
	});

	it('keeps missing observation ages distinct and never fabricates freshness', () => {
		const unobserved = node({
			observation_age_seconds: null,
			inventory_age_seconds: null,
			metadata_received_at_ms: receivedAt
		});
		expect(hostNote(buildFleetBriefing(overview, [unobserved], [], receivedAt + 120_000))).toBe(
			'1 hosts have no observation age'
		);
		expect(hostNote(buildFleetBriefing(overview, [], [], receivedAt))).toBe('No hosts reported');
	});
});

function incident(overrides: Partial<Incident> = {}): Incident {
	return {
		alert_id: 'alert-1',
		status: 'firing',
		severity: 'critical',
		rule_id: 'rule-1',
		rule_revision: 1,
		dedup_key: 'rule-1:vm:vm-1',
		target_kind: 'vm',
		target_id: 'vm-1',
		node_id: 'node-1',
		message: 'CPU pressure',
		last_observed: '0.94 (vm.cpu.capacity_ratio)',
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

describe('overview metric provenance and counts', () => {
	it('labels global counts, observed vs desired state and missing observations', () => {
		const model = {
			...createOverview('ready'),
			nodes_total: 3,
			nodes_degraded: 1,
			vms_total: 5,
			vms_observed_running: 2,
			vms_desired_running: 4,
			vms_observed_unknown: 2
		};
		const metrics = buildOverviewMetrics(model);
		const hosts = metrics.find((metric) => metric.id === 'hosts')!;
		const observed = metrics.find((metric) => metric.id === 'observed-running')!;
		const desired = metrics.find((metric) => metric.id === 'desired-running')!;
		const unobserved = metrics.find((metric) => metric.id === 'unobserved')!;

		expect(hosts.scope).toContain('Global');
		expect(hosts.value).toBe(3);
		expect(hosts.note).toContain('source: overview API');
		expect(observed.scope).toContain('Observed');
		expect(observed.unit).toBe('of 5 instances');
		expect(observed.note).toContain('2 without an observation');
		expect(desired.scope).toContain('Desired');
		expect(desired.note).toContain('not an observation');
		expect(unobserved.value).toBe(2);
		expect(unobserved.note).toContain('Missing telemetry');
	});

	it('separates the global active-task count from recent operations shown', () => {
		const summary = buildActiveChangesSummary(
			{
				...createOverview('ready'),
				active_tasks: 7,
				recent_tasks: [1, 2, 3, 4, 5, 6].map((index) => ({
					task_id: `task-${index}`,
					status: 'Running',
					summary: 'Start',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					operation: 'Start',
					started_unix_ms: 1
				}))
			},
			4,
			4
		);
		expect(summary).toEqual({
			activeTotal: 7,
			recentShown: 4,
			recentTotal: 6,
			scopeLabel: 'Global fleet count',
			source: 'overview API · recent operations are not filtered'
		});
	});
});

describe('capacity and allocation truthfulness', () => {
	it('classifies pressure thresholds and treats invalid/missing values as unknown', () => {
		expect(classifyCapacityPressure(null, 10)).toEqual({ level: 'unknown', ratio: null });
		expect(classifyCapacityPressure(1, 0)).toEqual({ level: 'unknown', ratio: null });
		expect(classifyCapacityPressure(0, 10).level).toBe('normal');
		expect(classifyCapacityPressure(7.9, 10).level).toBe('normal');
		expect(classifyCapacityPressure(8, 10).level).toBe('warning');
		expect(classifyCapacityPressure(8.99, 10).level).toBe('warning');
		expect(classifyCapacityPressure(9, 10).level).toBe('critical');
		expect(classifyCapacityPressure(10, 10).level).toBe('critical');
	});

	it('reports missing capacity telemetry explicitly instead of inventing numbers', () => {
		const empty = buildCapacityOverview([]);
		expect(empty.cards).toHaveLength(2);
		expect(empty.cards.every((card) => card.missingTelemetry)).toBe(true);
		expect(empty.cards.every((card) => card.value === 'Not reported')).toBe(true);
		expect(empty.cards.every((card) => card.sampleAgeLabel === 'Sample age: not reported')).toBe(
			true
		);
		expect(empty.cards[0].detail).toContain('Missing telemetry');
		expect(empty.cards[0].detail).toContain('Live utilization telemetry: not reported');
		expect(empty.cards[0].source).toContain('Node placement projection');
		expect(empty.utilizationStatus).toBe('not_reported');

		const partial = buildCapacityOverview([
			node({
				id: 'node-reported',
				name: 'hv-reported',
				metadata_received_at_ms: 1_000_000,
				placement: {
					evidence_age_seconds: 125,
					cpu_threads: 16,
					cpu_committed: 4,
					memory_bytes: 1024,
					memory_committed: 1024
				}
			}),
			node({ id: 'node-missing', name: 'hv-missing', placement: null })
		], 1_000_000);
		expect(partial.reportingHosts).toBe(1);
		expect(partial.totalHosts).toBe(2);
		expect(partial.missingHosts).toBe(1);
		expect(partial.cards[0].missingTelemetry).toBe(false);
		expect(partial.cards[0].value).toBe('4 / 16 threads');
		expect(partial.cards[0].sampleAgeLabel).toBe('Sample age: 2m ago');
		expect(partial.cards[0].detail).toContain('1 of 2 hosts have no CPU placement capacity report');
		expect(partial.cards[1].detail).toContain('not live utilization');
	});

	it('emits pressure hotspots with units and sample age at warning and critical thresholds', () => {
		const overview = buildCapacityOverview([
			node({
				id: 'node-a',
				name: 'hv-a',
				metadata_received_at_ms: 1_000_000,
				placement: {
					evidence_age_seconds: 10,
					cpu_threads: 10,
					cpu_committed: 8,
					memory_bytes: 1024,
					memory_committed: 921.6
				}
			})
		], 1_000_000);
		expect(overview.hotspots).toHaveLength(2);
		const cpu = overview.hotspots.find((hotspot) => hotspot.resource === 'cpu')!;
		const memory = overview.hotspots.find((hotspot) => hotspot.resource === 'memory')!;
		expect(cpu.level).toBe('warning');
		expect(cpu.detail).toContain('8 / 10 threads');
		expect(cpu.detail).toContain('not live utilization');
		expect(cpu.sampleAgeSeconds).toBe(10);
		expect(memory.level).toBe('critical');
		expect(memory.detail).toContain('922 B / 1.0 KiB committed');
		expect(memory.detail).toContain('not live utilization');
		expect(overview.cards.find((card) => card.id === 'cpu-allocation')?.level).toBe('warning');
		expect(overview.cards.find((card) => card.id === 'memory-allocation')?.level).toBe('critical');
	});
});

describe('host inventory scope disclosure', () => {
	it('labels complete host inventory as global and partial/truncated scope truthfully', () => {
		const nodes = Array.from({ length: 3 }, (_, index) =>
			node({
				id: `node-${index + 1}`,
				name: `hv-${index + 1}`,
				placement: {
					evidence_age_seconds: 0,
					cpu_threads: 10,
					cpu_committed: 2,
					memory_bytes: 100,
					memory_committed: 10
				}
			})
		);
		const complete = buildCapacityOverview(nodes, 1_000_000, {
			loaded: 3,
			total: 3,
			complete: true,
			error: null
		});
		expect(complete.scopeComplete).toBe(true);
		expect(complete.scopeLabel).toContain('Global fleet allocation');
		expect(complete.scopeLabel).toContain('3 of 3 hosts reporting capacity');

		const partial = buildCapacityOverview(nodes, 1_000_000, {
			loaded: 3,
			total: 101,
			complete: false,
			error: 'Host inventory page 2 failed: network down'
		});
		expect(partial.scopeComplete).toBe(false);
		expect(partial.scopeLabel).toContain('Partial host inventory');
		expect(partial.scopeLabel).toContain('3 of 3 loaded hosts reporting capacity');
		expect(partial.scopeLabel).toContain('3 of 101 fleet hosts loaded');
		expect(partial.scopeLabel).toContain('Host inventory page 2 failed');
		expect(partial.scopeLabel).not.toContain('Global fleet allocation');
		expect(partial.cards[0].detail).toContain('not live utilization');

		const briefing = buildFleetBriefing(
			{ ...overview, nodes_total: 101 },
			nodes,
			[],
			1_000_000,
			false,
			{
				loaded: 3,
				total: 101,
				complete: false,
				error: 'Host inventory page 2 failed: network down'
			}
		);
		const host = briefing.find((item) => item.label === 'Host reporting')!;
		expect(host.note).toContain('Partial host inventory: 3 of 101 hosts loaded');
		expect(host.note).toContain('Host inventory page 2 failed');
		expect(host.note).not.toBe('Host observations are fresh');
	});
});

describe('active task status handling', () => {
	it('highlights RetryPending and AwaitingOperatorInput resources as active and excludes terminal tasks', () => {
		const tasks = formatRecentTasks([
			{
				task_id: 'retry',
				status: 'RetryPending',
				summary: 'Retry',
				resource_kind: 'vm',
				resource_id: 'vm-retry',
				operation: 'Start',
				started_unix_ms: 1
			},
			{
				task_id: 'await',
				status: 'AwaitingOperatorInput',
				summary: 'Await',
				resource_kind: 'vm',
				resource_id: 'vm-await',
				operation: 'Resize',
				started_unix_ms: 2
			},
			{
				task_id: 'queued',
				status: 'Queued',
				summary: 'Queued',
				resource_kind: 'vm',
				resource_id: 'vm-queued',
				operation: 'Create',
				started_unix_ms: 3
			},
			{
				task_id: 'done',
				status: 'Succeeded',
				summary: 'Done',
				resource_kind: 'vm',
				resource_id: 'vm-done',
				operation: 'Start',
				started_unix_ms: 4
			},
			{
				task_id: 'failed',
				status: 'Failed',
				summary: 'Failed',
				resource_kind: 'vm',
				resource_id: 'vm-failed',
				operation: 'Start',
				started_unix_ms: 5
			}
		]);
		expect(getActiveTopologyResourceIds(tasks)).toEqual(['vm-retry', 'vm-await', 'vm-queued']);
	});
});

describe('actionable attention items', () => {
	it('groups duplicate incident signals without hiding independent incidents', () => {
		const items = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			incidents: [
				incident({ alert_id: 'alert-1', dedup_key: 'dup', message: 'CPU pressure' }),
				incident({ alert_id: 'alert-2', dedup_key: 'dup', message: 'CPU pressure' }),
				incident({
					alert_id: 'alert-3',
					dedup_key: 'independent',
					severity: 'warning',
					target_kind: 'node',
					target_id: 'node-1',
					message: 'Disk latency'
				})
			],
			incidentsTotal: 3
		});
		const incidentItems = items.filter((item) => item.kind === 'incident');
		expect(incidentItems).toHaveLength(2);
		const grouped = incidentItems.find((item) => item.grouped)!;
		expect(grouped.count).toBe(2);
		expect(grouped.meta).toContain('2 duplicate signals grouped');
		expect(grouped.links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/vms/vm-1', '/alerts?tab=incidents', '/vms/vm-1?tab=metrics'])
		);
		const independent = incidentItems.find((item) => !item.grouped)!;
		expect(independent.title).toBe('Disk latency');
		expect(independent.links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/nodes/node-1', '/alerts?tab=incidents', '/nodes/node-1?tab=monitoring'])
		);
	});

	it('links failed operations, degraded live updates and capacity pressure to investigation routes', () => {
		const model = {
			...createOverview('ready'),
			recent_tasks: [
				{
					task_id: 'task-failed',
					status: 'Failed',
					summary: 'Create vm-1',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					operation: 'Create',
					started_unix_ms: 1,
					error_code: 'PLACEMENT_FAILED',
					error_message: 'No host with enough capacity'
				}
			]
		};
		const capacity = buildCapacityOverview([
			node({
				id: 'node-hot',
				name: 'hv-hot',
				placement: {
					evidence_age_seconds: 5,
					cpu_threads: 10,
					cpu_committed: 9,
					memory_bytes: 100,
					memory_committed: 10
				}
			})
		], 1_000_000);
		const items = buildAttentionItems({
			overview: model,
			nodes: [],
			liveDegraded: true,
			liveLabel: 'Live updates unavailable/polling',
			capacity
		});
		const failed = items.find((item) => item.kind === 'failed-operation')!;
		expect(failed.severity).toBe('critical');
		expect(failed.links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/vms/vm-1', '/tasks/task-failed', '/tasks?status=failed'])
		);
		expect(failed.meta).toContain('Cause PLACEMENT_FAILED');
		expect(failed.detail).toContain('No host with enough capacity');

		const freshness = items.find((item) => item.kind === 'freshness')!;
		expect(freshness.title).toBe('Live updates degraded');
		expect(freshness.links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/tasks', '/tasks?status=failed'])
		);

		const hotspot = items.find((item) => item.kind === 'capacity')!;
		expect(hotspot.severity).toBe('critical');
		expect(hotspot.meta).toContain('Sample age');
		expect(hotspot.meta).toContain('Source: node placement projection');
		expect(hotspot.links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/nodes/node-hot', '/nodes/node-hot?tab=monitoring'])
		);

		// Kind priority: failed operations, then freshness, then capacity.
		expect(items.map((item) => item.kind).slice(0, 3)).toEqual([
			'failed-operation',
			'freshness',
			'capacity'
		]);
	});

	it('keeps critical indicators pinned when attention is hidden or collapsed', () => {
		const items = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			liveDegraded: true,
			capacity: buildCapacityOverview([
				node({
					id: 'node-warn',
					name: 'hv-warn',
					placement: {
						evidence_age_seconds: 0,
						cpu_threads: 10,
						cpu_committed: 8,
						memory_bytes: 100,
						memory_committed: 10
					}
				}),
				node({
					id: 'node-crit',
					name: 'hv-crit',
					placement: {
						evidence_age_seconds: 0,
						cpu_threads: 10,
						cpu_committed: 10,
						memory_bytes: 100,
						memory_committed: 10
					}
				})
			])
		});
		expect(selectCriticalPinItems(items, true, false)).toEqual([]);
		const pinnedCollapsed = selectCriticalPinItems(items, true, true);
		expect(pinnedCollapsed.some((item) => item.kind === 'freshness')).toBe(true);
		expect(
			pinnedCollapsed.some((item) => item.kind === 'capacity' && item.severity === 'critical')
		).toBe(true);
		expect(
			pinnedCollapsed.some((item) => item.kind === 'capacity' && item.severity === 'warning')
		).toBe(false);
		const pinnedHidden = selectCriticalPinItems(items, false, false);
		expect(pinnedHidden.length).toBe(pinnedCollapsed.length);
	});
});

describe('dashboard panel preferences', () => {
	it('keeps topology collapsed by default and normalizes malformed stored preferences', () => {
		expect(dashboardPanelStorageKey).toBe('chv.fleet-overview.panels.v1');
		expect(defaultPanelCollapsedState.topology).toBe(true);
		expect(defaultPanelState.topology).toBe(true);

		expect(normalizePanelPreferences(null)).toEqual({
			visible: { ...defaultPanelState },
			collapsed: { ...defaultPanelCollapsedState }
		});
		expect(normalizePanelPreferences('bad')).toEqual({
			visible: { ...defaultPanelState },
			collapsed: { ...defaultPanelCollapsedState }
		});
		expect(
			normalizePanelPreferences({
				visible: { attention: false, topology: 'yes' },
				collapsed: { attention: true, topology: false }
			})
		).toEqual({
			visible: { ...defaultPanelState, attention: false },
			collapsed: { ...defaultPanelCollapsedState, attention: true, topology: false }
		});
	});
});

describe('overview alert fallback attention items', () => {
	it('groups identical overview alerts and keeps a truthful unresolved summary when detail rows are absent', () => {
		const model = {
			...createOverview('ready'),
			unresolved_alerts: 3,
			alerts: [
				{ summary: 'Host unreachable', scope: 'node-1', severity: 'critical' as const },
				{ summary: 'Host unreachable', scope: 'node-1', severity: 'critical' as const }
			]
		};
		const items = buildAttentionItems({ overview: model, nodes: [] });
		const grouped = items.filter((item) => item.kind === 'incident');
		expect(grouped).toHaveLength(1);
		expect(grouped[0].count).toBe(2);
		expect(grouped[0].grouped).toBe(true);
		expect(grouped[0].meta).toContain('2 duplicate signals grouped');
		expect(grouped[0].meta).toContain('Showing 2 of 3 unresolved alerts');
		expect(grouped[0].meta).toContain('1 not included in overview alert rows');
		expect(grouped[0].links).toEqual([
			expect.objectContaining({ label: 'Open incidents', href: '/alerts?tab=incidents' })
		]);

		const summaryItems = buildAttentionItems({
			overview: { ...createOverview('ready'), unresolved_alerts: 3, alerts: [] },
			nodes: []
		});
		expect(summaryItems).toHaveLength(1);
		expect(summaryItems[0].title).toBe('3 unresolved incidents reported');
		expect(summaryItems[0].count).toBe(3);
		expect(summaryItems[0].meta).toContain('source: overview API');
	});

	it('discloses shown and omitted overview alert rows when unresolved_alerts exceeds the row cap', () => {
		const alerts = Array.from({ length: 5 }, (_, index) => ({
			summary: `Incident ${index + 1}`,
			scope: `node-${index + 1}`,
			severity: 'warning' as const
		}));
		const items = buildAttentionItems({
			overview: { ...createOverview('ready'), unresolved_alerts: 8, alerts },
			nodes: []
		});
		const incidentItems = items.filter((item) => item.kind === 'incident');
		expect(incidentItems).toHaveLength(5);
		for (const item of incidentItems) {
			expect(item.meta).toContain('Showing 5 of 8 unresolved alerts');
			expect(item.meta).toContain('3 not included in overview alert rows');
		}
	});

	it('explicitly discloses fallback error and retained stale incident data', () => {
		const fallback = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [{ summary: 'Host unreachable', scope: 'node-1', severity: 'critical' }]
			},
			nodes: [],
			incidentsState: 'error',
			incidentsStale: false,
			incidentsLoaded: false
		});
		const fallbackIncident = fallback.find((item) => item.kind === 'incident')!;
		expect(fallbackIncident.meta).toContain('Incident detail request failed');
		expect(fallbackIncident.meta).toContain('Showing 1 of 1 unresolved alerts');

		const stale = buildAttentionItems({
			overview: { ...createOverview('ready'), unresolved_alerts: 1 },
			nodes: [],
			incidents: [incident({ alert_id: 'alert-retained', status: 'firing' })],
			incidentsTotal: 1,
			incidentsState: 'error',
			incidentsStale: true,
			incidentsLoaded: true
		});
		const staleIncident = stale.find((item) => item.kind === 'incident')!;
		expect(staleIncident.title).toBe('CPU pressure');
		expect(staleIncident.meta).toContain('Stale: incident refresh failed');
		expect(staleIncident.meta).toContain('showing last successful incident details');
	});

	it('shows a loading state before declaring an empty incident feed clear', () => {
		const items = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			incidentsState: 'loading',
			incidentsLoaded: false
		});
		expect(items).toHaveLength(1);
		expect(items[0].title).toBe('Loading incident details…');
	});
});

describe('separate failure task acquisition and links', () => {
	function failureRow(overrides: Record<string, unknown> = {}) {
		return {
			task_id: 'old-failed',
			status: 'Failed',
			operation: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-old',
			actor: 'admin',
			started_unix_ms: 1,
			finished_unix_ms: 2,
			error_code: 'PLACEMENT_FAILED',
			error_message: 'No schedulable host',
			...overrides
		};
	}

	it('exposes failures outside overview recent_tasks and deduplicates shared task ids', () => {
		const overviewModel = {
			...createOverview('ready'),
			recent_tasks: Array.from({ length: 5 }, (_, index) => ({
				task_id: `new-${index}`,
				status: 'Succeeded',
				summary: 'Start',
				resource_kind: 'vm',
				resource_id: `vm-${index}`,
				operation: 'Start',
				started_unix_ms: 100 + index
			}))
		};
		const items = buildAttentionItems({
			overview: overviewModel,
			nodes: [],
			failureTasks: [failureRow()],
			failureTasksTotal: 1,
			failureTasksState: 'ready',
			failureTasksLoaded: true
		});
		const failedItems = items.filter((item) => item.kind === 'failed-operation');
		expect(failedItems).toHaveLength(1);
		expect(failedItems[0].taskId).toBe('old-failed');
		expect(failedItems[0].meta).toContain('Source: tasks API (failed, rejected, conflict)');
		expect(failedItems[0].links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/tasks/old-failed', '/tasks?status=failed'])
		);

		const deduped = buildAttentionItems({
			overview: {
				...overviewModel,
				recent_tasks: [
					...overviewModel.recent_tasks,
					{
						task_id: 'old-failed',
						status: 'Failed',
						summary: 'CreateVm',
						resource_kind: 'vm',
						resource_id: 'vm-old',
						operation: 'CreateVm',
						started_unix_ms: 1,
						error_code: null,
						error_message: null
					}
				]
			},
			nodes: [],
			failureTasks: [failureRow()],
			failureTasksTotal: 1,
			failureTasksState: 'ready',
			failureTasksLoaded: true
		});
		expect(deduped.filter((item) => item.kind === 'failed-operation')).toHaveLength(1);
	});

	it('links rejected and conflict review actions to status-appropriate task filters and discloses bounded totals', () => {
		const items = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			failureTasks: [
				failureRow({ task_id: 'rejected-1', status: 'Rejected' }),
				failureRow({ task_id: 'conflict-1', status: 'Conflict' })
			],
			failureTasksTotal: 137,
			failureTasksState: 'ready',
			failureTasksLoaded: true
		});
		const rejected = items.find((item) => item.taskId === 'rejected-1')!;
		const conflict = items.find((item) => item.taskId === 'conflict-1')!;
		expect(rejected.severity).toBe('warning');
		expect(rejected.links.find((link) => link.label === 'Review failed tasks')?.href).toBe(
			'/tasks?status=rejected'
		);
		expect(conflict.links.find((link) => link.label === 'Review failed tasks')?.href).toBe(
			'/tasks?status=conflict'
		);
		expect(rejected.meta).toContain('Showing 2 of 137 failed/rejected/conflict tasks');
		expect(failedTaskFilterHref('Failed')).toBe('/tasks?status=failed');
		expect(failedTaskFilterHref('Rejected')).toBe('/tasks?status=rejected');
		expect(failedTaskFilterHref('Conflict')).toBe('/tasks?status=conflict');
		expect(failedTaskFilterHref('Cancelled')).toBe('/tasks');
	});
});

describe('merged monitoring incidents and overview operational alerts', () => {
	it('renders an independent operational alert alongside a monitoring incident and dedupes the represented monitoring row', () => {
		const items = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 3,
				alerts: [
					{
						alert_id: 'alert-inc-1',
						summary: 'CPU pressure',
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
			},
			nodes: [node({ id: 'node-1', name: 'hv-01' })],
			incidents: [
				incident({
					alert_id: 'alert-inc-1',
					message: 'CPU pressure',
					severity: 'critical',
					target_kind: 'node',
					target_id: 'node-1'
				})
			],
			incidentsTotal: 1
		});
		const monitoring = items.filter((item) => item.kind === 'incident');
		expect(monitoring).toHaveLength(1);
		expect(monitoring[0].title).toBe('CPU pressure');
		expect(monitoring[0].incidentId).toBe('alert-inc-1');

		const operational = items.filter((item) => item.kind === 'operational-alert');
		expect(operational).toHaveLength(1);
		expect(operational[0].title).toBe('Certificate expires in 2 days');
		expect(operational[0].targetKind).toBe('node');
		expect(operational[0].targetId).toBe('node-1');
		expect(operational[0].meta).toContain('Source: operational alert');
		expect(operational[0].meta).toContain(
			'Showing 2 overview alert rows of 3 unresolved alerts'
		);
		expect(operational[0].meta).toContain('1 matched monitoring incident');
		expect(operational[0].meta).toContain('1 not included in overview alert rows');
		expect(operational[0].links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/nodes/node-1', '/alerts', '/events'])
		);
	});

	it('does not double-render monitoring-only overview rows (by id or content) and keeps explicit operational duplicates independent', () => {
		const monitoringOnly = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 2,
				alerts: [
					{
						alert_id: 'alert-1',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'critical',
						source: 'monitoring'
					},
					{
						alert_id: 'alert-1',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'critical',
						source: 'monitoring'
					}
				]
			},
			nodes: [],
			incidents: [incident({ alert_id: 'alert-1', message: 'CPU pressure' })]
		});
		expect(monitoringOnly.filter((item) => item.id.startsWith('incident:'))).toHaveLength(1);
		expect(monitoringOnly.filter((item) => item.kind === 'operational-alert')).toHaveLength(0);
		expect(monitoringOnly.some((item) => item.id === 'alert:overview-omitted')).toBe(false);
		// Two overview rows both matched one loaded monitoring incident; the
		// count mismatch is disclosed rather than silently dropped.
		expect(monitoringOnly.find((item) => item.id === 'alert:overview-unresolved-mismatch')).toBeDefined();

		const contentMatch = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [
					{
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'warning',
						source: 'monitoring',
						target_kind: 'vm',
						target_id: 'vm-1'
					}
				]
			},
			nodes: [],
			incidents: [
				incident({ alert_id: 'alert-2', message: 'CPU pressure', severity: 'warning' })
			]
		});
		expect(contentMatch.filter((item) => item.kind === 'incident')).toHaveLength(1);
		expect(contentMatch.some((item) => item.id.startsWith('alert:'))).toBe(false);

		const missingTargetContent = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [
					{
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'warning',
						source: 'monitoring'
					}
				]
			},
			nodes: [],
			incidents: [
				incident({ alert_id: 'alert-2', message: 'CPU pressure', severity: 'warning' })
			]
		});
		expect(missingTargetContent.filter((item) => item.kind === 'incident')).toHaveLength(2);

		const sameTextOperational = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [
					{
						alert_id: 'op-cpu',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'warning',
						source: 'operational'
					}
				]
			},
			nodes: [],
			incidents: [incident({ alert_id: 'alert-3', message: 'CPU pressure', severity: 'warning' })]
		});
		expect(sameTextOperational.filter((item) => item.kind === 'incident')).toHaveLength(1);
		expect(sameTextOperational.filter((item) => item.kind === 'operational-alert')).toHaveLength(1);

		const sameIdOperational = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [
					{
						alert_id: 'shared-alert-id',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'warning',
						source: 'operational'
					}
				]
			},
			nodes: [],
			incidents: [
				incident({ alert_id: 'shared-alert-id', message: 'CPU pressure', severity: 'warning' })
			]
		});
		expect(sameIdOperational.filter((item) => item.kind === 'incident')).toHaveLength(1);
		expect(sameIdOperational.filter((item) => item.kind === 'operational-alert')).toHaveLength(1);
	});

	it('keeps a distinct alert_id or incompatible target independent from a loaded incident', () => {
		// Repro A: the overview names alert-vm2 on vm-2 while the only loaded
		// incident is alert-1 on vm-1 with the same message/severity. Content
		// fallback must not suppress the distinct overview alert row.
		const distinctId = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 2,
				alerts: [
					{
						alert_id: 'alert-vm2',
						source: 'monitoring',
						target_kind: 'vm',
						target_id: 'vm-2',
						summary: 'CPU pressure',
						severity: 'warning',
						scope: 'Cluster'
					}
				]
			},
			nodes: [],
			incidents: [
				incident({
					alert_id: 'alert-1',
					target_kind: 'vm',
					target_id: 'vm-1',
					message: 'CPU pressure',
					severity: 'warning'
				})
			]
		});
		expect(distinctId.filter((item) => item.kind === 'incident')).toHaveLength(2);
		const vm2Row = distinctId.find((item) => item.id.includes('alert-vm2'));
		expect(vm2Row).toBeDefined();
		expect(vm2Row?.targetKind).toBe('vm');
		expect(vm2Row?.targetId).toBe('vm-2');
		expect(vm2Row?.incidentId).toBe('alert-vm2');
		expect(vm2Row?.meta).toContain('Source: monitoring alert');
		expect(vm2Row?.meta).toContain('Showing 1 of 2 unresolved alerts');
		expect(vm2Row?.meta).toContain('1 not included in overview alert rows');
		expect(vm2Row?.meta).not.toContain('matched monitoring incident');
		expect(distinctId.some((item) => item.id === 'incident:rule-1:vm:vm-1')).toBe(true);

		// A matching alert_id with an incompatible target also stays independent.
		const incompatibleTarget = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [
					{
						alert_id: 'alert-1',
						source: 'monitoring',
						target_kind: 'node',
						target_id: 'node-9',
						summary: 'CPU pressure',
						severity: 'warning',
						scope: 'Cluster'
					}
				]
			},
			nodes: [],
			incidents: [incident({ alert_id: 'alert-1', message: 'CPU pressure', severity: 'warning' })]
		});
		expect(incompatibleTarget.filter((item) => item.kind === 'incident')).toHaveLength(2);
		expect(incompatibleTarget.some((item) => item.id.includes('alert-1'))).toBe(true);
	});

	it('does not merge a legacy overview alert without source or alert_id into a monitoring incident', () => {
		// Repro B: backward-compatible payload missing source/alert_id must not
		// be silently classified as the loaded monitoring incident.
		const items = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 1,
				alerts: [
					{
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'warning'
					}
				]
			},
			nodes: [],
			incidents: [
				incident({
					alert_id: 'alert-1',
					message: 'CPU pressure',
					severity: 'warning'
				})
			]
		});
		expect(items.filter((item) => item.kind === 'incident')).toHaveLength(2);
		const legacy = items.find((item) => item.id.startsWith('alert:overview:'));
		expect(legacy).toBeDefined();
		expect(legacy?.meta).toContain('source: overview alerts');
		expect(legacy?.meta).not.toContain('matched monitoring incident');
		expect(items.some((item) => item.id === 'incident:rule-1:vm:vm-1')).toBe(true);
	});

	it('requires raw normalized severity agreement for content fallback merges', () => {
		const buildWithSeverities = (
			overviewSeverity: string | null | undefined,
			incidentSeverity: Incident['severity'] | undefined
		) =>
			buildAttentionItems({
				overview: {
					...createOverview('ready'),
					unresolved_alerts: 1,
					alerts: [
						{
							summary: 'CPU pressure',
							scope: 'Cluster',
							severity: overviewSeverity,
							source: 'monitoring',
							target_kind: 'vm',
							target_id: 'vm-1'
						}
					]
				},
				nodes: [],
				incidents: [
					incident({
						alert_id: 'alert-1',
						message: 'CPU pressure',
						severity: incidentSeverity as Incident['severity']
					})
				]
			});

		for (const severity of [undefined, '', '   ', 'CRITICAL', 'unknown', 'fatal']) {
			const items = buildWithSeverities(severity, 'warning');
			expect(items.filter((item) => item.kind === 'incident')).toHaveLength(2);
			expect(items.some((item) => item.id.startsWith('alert:'))).toBe(true);
		}

		for (const severity of ['warning', 'WARNING', 'Warning', '  warning  ']) {
			const items = buildWithSeverities(severity, 'warning');
			expect(items.filter((item) => item.kind === 'incident')).toHaveLength(1);
			expect(items.some((item) => item.id.startsWith('alert:'))).toBe(false);
		}

		const uppercaseCriticalMatches = buildWithSeverities(' CRITICAL ', 'critical');
		expect(uppercaseCriticalMatches.filter((item) => item.kind === 'incident')).toHaveLength(1);

		for (const incidentSeverity of [undefined, '', 'CRITICAL'] as Array<
			Incident['severity'] | undefined
		>) {
			const items = buildWithSeverities('warning', incidentSeverity);
			expect(items.filter((item) => item.kind === 'incident')).toHaveLength(2);
		}
	});

	it('keeps duplicate alert_id rows with conflicting metadata independent and groups genuine duplicates', () => {
		const baseAlert = {
			alert_id: 'dup',
			summary: 'CPU pressure',
			scope: 'Cluster',
			severity: 'warning',
			source: 'monitoring',
			target_kind: 'vm',
			target_id: 'vm-1'
		};
		const buildWithSecond = (second: Record<string, unknown>) =>
			buildAttentionItems({
				overview: {
					...createOverview('ready'),
					unresolved_alerts: 2,
					alerts: [baseAlert, { ...baseAlert, ...second }]
				},
				nodes: [],
				incidents: []
			});

		const distinctTargets = buildWithSecond({ target_id: 'vm-2' });
		const alertItems = distinctTargets.filter(
			(item) => item.kind === 'incident' && item.id.startsWith('alert:')
		);
		expect(alertItems).toHaveLength(2);
		const vm1 = alertItems.find((item) => item.targetId === 'vm-1')!;
		const vm2 = alertItems.find((item) => item.targetId === 'vm-2')!;
		expect(vm1.count).toBe(1);
		expect(vm2.count).toBe(1);
		expect(vm1.grouped).toBe(false);
		expect(vm2.grouped).toBe(false);
		expect(vm1.incidentId).toBe('dup');
		expect(vm2.incidentId).toBe('dup');
		expect(vm1.links.map((link) => link.href)).toContain('/vms/vm-1');
		expect(vm2.links.map((link) => link.href)).toContain('/vms/vm-2');
		expect(vm1.meta).toContain('Source: monitoring alert');
		expect(vm2.meta).toContain('Source: monitoring alert');
		expect(vm1.meta).not.toContain('duplicate signals grouped');
		expect(vm2.meta).not.toContain('duplicate signals grouped');

		for (const second of [
			{ summary: 'Memory pressure' },
			{ severity: 'critical' },
			{ scope: 'node-1' },
			{ source: 'operational' }
		]) {
			const items = buildWithSecond(second);
			expect(items.filter((item) => item.kind !== 'capacity')).toHaveLength(2);
		}

		const identical = buildWithSecond({});
		const grouped = identical.filter(
			(item) => item.kind === 'incident' && item.id.startsWith('alert:')
		);
		expect(grouped).toHaveLength(1);
		expect(grouped[0].count).toBe(2);
		expect(grouped[0].grouped).toBe(true);
		expect(grouped[0].meta).toContain('2 duplicate signals grouped');
		expect(grouped[0].meta).toContain('Source: monitoring alert');
		expect(grouped[0].targetId).toBe('vm-1');
		expect(grouped[0].links.map((link) => link.href)).toContain('/vms/vm-1');
	});

	it('discloses an overview unresolved total that differs from loaded monitoring incidents', () => {
		const items = buildAttentionItems({
			overview: { ...createOverview('ready'), unresolved_alerts: 2, alerts: [] },
			nodes: [],
			incidents: [incident({ alert_id: 'alert-1', message: 'CPU pressure' })]
		});
		const mismatch = items.find((item) => item.id === 'alert:overview-unresolved-mismatch');
		expect(mismatch).toBeDefined();
		expect(mismatch?.title).toContain('Overview reports 2 unresolved alerts');
		expect(mismatch?.meta).toContain('Supplied alert rows: 0');
		expect(mismatch?.meta).toContain('Monitoring incidents loaded: 1');
	});
});

describe('failure task lookup state without failure candidates', () => {
	it('emits a loading attention item before declaring failure tasks clear', () => {
		const items = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			failureTasks: [],
			failureTasksState: 'loading',
			failureTasksLoaded: false
		});
		const lookup = items.find((item) => item.id === 'task:failure-lookup-loading');
		expect(lookup).toBeDefined();
		expect(lookup?.kind).toBe('failed-operation');
		expect(lookup?.severity).toBe('info');
		expect(lookup?.title).toBe('Loading failed/rejected/conflict tasks…');
		expect(lookup?.links.map((link) => link.href)).toContain('/tasks');
	});

	it('emits error and retained-stale attention items with failed statuses when no candidates exist', () => {
		const errorItems = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			failureTasks: [],
			failureTasksTotal: 0,
			failureTasksState: 'error',
			failureTasksLoaded: false,
			failureTasksStale: false,
			failureTasksFailedStatuses: ['failed', 'rejected', 'conflict']
		});
		const unavailable = errorItems.find((item) => item.id === 'task:failure-lookup');
		expect(unavailable).toBeDefined();
		expect(unavailable?.title).toBe('Failed/rejected/conflict task lookup unavailable');
		expect(unavailable?.meta).toContain('failed statuses: failed, rejected, conflict');
		expect(unavailable?.links.map((link) => link.href)).toEqual(
			expect.arrayContaining(['/tasks?status=failed', '/tasks'])
		);

		const staleItems = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			failureTasks: [],
			failureTasksTotal: 0,
			failureTasksState: 'error',
			failureTasksLoaded: true,
			failureTasksStale: true,
			failureTasksFailedStatuses: ['failed', 'rejected', 'conflict']
		});
		const stale = staleItems.find((item) => item.id === 'task:failure-lookup');
		expect(stale?.title).toBe('Failed/rejected/conflict task refresh failed');
		expect(stale?.meta).toContain('Stale: failure-task refresh failed');
		expect(stale?.detail).toContain('last successful task acquisition');
	});

	it('discloses partial status failures alongside surviving rows', () => {
		const items = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			failureTasks: [
				{
					task_id: 'task-failed-1',
					status: 'Failed',
					operation: 'CreateVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					started_unix_ms: 1
				} as any
			],
			failureTasksTotal: 1,
			failureTasksState: 'error',
			failureTasksPartial: true,
			failureTasksFailedStatuses: ['rejected'],
			failureTasksLoaded: true,
			failureTasksStale: false
		});
		const taskItem = items.find((item) => item.taskId === 'task-failed-1');
		expect(taskItem?.meta).toContain('Partial failure: rejected task query failed');
		expect(items.find((item) => item.id === 'task:failure-lookup')).toBeUndefined();

		const emptyPartial = buildAttentionItems({
			overview: createOverview('ready'),
			nodes: [],
			failureTasks: [],
			failureTasksTotal: 0,
			failureTasksState: 'error',
			failureTasksPartial: true,
			failureTasksFailedStatuses: ['rejected'],
			failureTasksLoaded: true,
			failureTasksStale: false
		});
		const lookup = emptyPartial.find((item) => item.id === 'task:failure-lookup');
		expect(lookup?.title).toBe('Failed/rejected/conflict task lookup partially unavailable');
		expect(lookup?.meta).toContain('Partial failure: rejected task query failed');
	});
});


describe('incident status copy and overview fallback availability', () => {
	const emptyReady = createOverview('ready');
	const alertReady = {
		...createOverview('ready'),
		unresolved_alerts: 1,
		alerts: [{ summary: 'Host unreachable', scope: 'Cluster', severity: 'warning' as const }]
	};

	it('never claims an overview alert summary is shown when none is available', () => {
		expect(hasOverviewAlertFallback(emptyReady)).toBe(false);
		expect(hasOverviewAlertFallback(createOverview('empty'))).toBe(false);
		expect(hasOverviewAlertFallback(alertReady)).toBe(true);

		const missing = buildIncidentStatusText({
			overview: emptyReady,
			incidentsState: 'error',
			incidentsStale: false,
			incidentsLoaded: false,
			incidentsCount: 0
		});
		expect(missing).toBe(
			'Incident details could not be loaded and no overview alert summary is available.'
		);
		expect(missing).not.toContain('overview alert summary is shown');

		const visible = buildAttentionItems({
			overview: emptyReady,
			nodes: [],
			incidentsState: 'error',
			incidentsStale: false,
			incidentsLoaded: false
		});
		const item = visible.find((entry) => entry.id === 'alert:incident-error')!;
		expect(item.detail).toBe(missing);
		expect(item.meta).toContain('no incident rows or overview alert summary available');
	});

	it('uses fallback copy only when overview alert rows or an unresolved total exist', () => {
		const withAlert = buildIncidentStatusText({
			overview: alertReady,
			incidentsState: 'error',
			incidentsStale: false,
			incidentsLoaded: false,
			incidentsCount: 0
		});
		expect(withAlert).toBe(
			'Incident details could not be loaded; overview alert summary is shown instead.'
		);
		const fallbackItem = buildAttentionItems({
			overview: alertReady,
			nodes: [],
			incidentsState: 'error',
			incidentsStale: false,
			incidentsLoaded: false
		}).find((entry) => entry.kind === 'incident')!;
		expect(fallbackItem.meta).toContain('showing overview alert summary');
		expect(fallbackItem.meta).not.toContain('no overview alert summary is available');

		const staleFallbackCopy = buildIncidentStatusText({
			overview: alertReady,
			incidentsState: 'error',
			incidentsStale: true,
			incidentsLoaded: true,
			incidentsCount: 0
		});
		expect(staleFallbackCopy).toBe(
			'Incident refresh failed; showing overview alert summary fallback (stale).'
		);
		const staleFallbackItem = buildAttentionItems({
			overview: alertReady,
			nodes: [],
			incidentsState: 'error',
			incidentsStale: true,
			incidentsLoaded: true
		}).find((entry) => entry.kind === 'incident')!;
		expect(staleFallbackItem.meta).toContain('Stale: incident refresh failed');
		expect(staleFallbackItem.meta).toContain('showing overview alert summary');

		const loadingFallbackCopy = buildIncidentStatusText({
			overview: alertReady,
			incidentsState: 'loading',
			incidentsLoaded: false,
			incidentsCount: 0
		});
		expect(loadingFallbackCopy).toBe(
			'Incident details loading; overview alert summary shown.'
		);
		const loadingFallbackItem = buildAttentionItems({
			overview: alertReady,
			nodes: [],
			incidentsState: 'loading',
			incidentsLoaded: false
		}).find((entry) => entry.kind === 'incident')!;
		expect(loadingFallbackItem.meta).toContain('Incident details loading');
		expect(loadingFallbackItem.meta).toContain('overview alert summary shown');

		const loadingNoFallback = buildIncidentStatusText({
			overview: emptyReady,
			incidentsState: 'loading',
			incidentsLoaded: false,
			incidentsCount: 0
		});
		expect(loadingNoFallback).toBe('Loading incident details.');
		const loadingItems = buildAttentionItems({
			overview: emptyReady,
			nodes: [],
			incidentsState: 'loading',
			incidentsLoaded: false
		});
		expect(loadingItems.find((entry) => entry.id === 'alert:incidents-loading')?.title).toBe(
			'Loading incident details…'
		);

		const loadingRetainedEmpty = buildIncidentStatusText({
			overview: emptyReady,
			incidentsState: 'loading',
			incidentsLoaded: true,
			incidentsCount: 0
		});
		expect(loadingRetainedEmpty).toBe(
			'Refreshing incident details; no current incident details are available.'
		);
		const refreshingItems = buildAttentionItems({
			overview: emptyReady,
			nodes: [],
			incidentsState: 'loading',
			incidentsLoaded: true
		});
		const refreshing = refreshingItems.find((entry) => entry.id === 'alert:incidents-loading')!;
		expect(refreshing.title).toBe('Refreshing incident details…');
		expect(refreshing.detail).toBe(loadingRetainedEmpty);
	});

	it('matches visible stale and partial states across ready and empty overviews', () => {
		for (const overview of [emptyReady, createOverview('empty')]) {
			const staleCopy = buildIncidentStatusText({
				overview,
				incidentsState: 'error',
				incidentsStale: true,
				incidentsLoaded: true,
				incidentsCount: 0
			});
			expect(staleCopy).toBe(
				'Incident details could not be refreshed and no overview alert summary is available (stale).'
			);
			const staleItem = buildAttentionItems({
				overview,
				nodes: [],
				incidentsState: 'error',
				incidentsStale: true,
				incidentsLoaded: true
			}).find((entry) => entry.id === 'alert:incident-error')!;
			expect(staleItem.detail).toBe(staleCopy);
			expect(staleItem.title).toBe('Incident details unavailable (stale)');
			expect(buildIncidentStatusText({ overview, incidentsState: 'ready' })).toBe('');
		}
		const readyFailures = buildAttentionItems({
			overview: emptyReady,
			nodes: [],
			incidentsState: 'ready',
			incidentsLoaded: true,
			failureTasksState: 'error',
			failureTasksPartial: true,
			failureTasksFailedStatuses: ['rejected'],
			failureTasksLoaded: true
		});
		expect(readyFailures.find((entry) => entry.id === 'task:failure-lookup')).toBeDefined();
		expect(
			buildIncidentStatusText({
				overview: emptyReady,
				incidentsState: 'ready',
				incidentsLoaded: true
			})
		).toBe('');
	});
});

describe('overview unresolved mismatch disclosure with matched rows', () => {
	it('discloses a mismatch when every overview row is represented but counts differ', () => {
		const items = buildAttentionItems({
			overview: {
				...createOverview('ready'),
				unresolved_alerts: 2,
				alerts: [
					{
						alert_id: 'alert-1',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'critical',
						source: 'monitoring'
					},
					{
						alert_id: 'alert-1',
						summary: 'CPU pressure',
						scope: 'Cluster',
						severity: 'critical',
						source: 'monitoring'
					}
				]
			},
			nodes: [],
			incidents: [incident({ alert_id: 'alert-1', message: 'CPU pressure' })]
		});
		expect(items.filter((item) => item.id.startsWith('incident:'))).toHaveLength(1);
		const mismatch = items.find((item) => item.id === 'alert:overview-unresolved-mismatch');
		expect(mismatch?.title).toContain('Overview reports 2 unresolved alerts');
		expect(mismatch?.detail).toContain('differs from loaded monitoring incident rows');
	});
});
