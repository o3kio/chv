import type { NodeWithResources, VM } from '#lib/api/types.ts';
import type { Incident } from '#lib/bff/alerting.ts';
import type { OverviewResponse, TaskListItem } from '#lib/bff/types.ts';
import type { ShellTone } from '#lib/shell/app-shell.ts';
import { targetHref } from '#lib/alerts/rules.ts';
import { formatBytes } from '#lib/monitoring/format.ts';
import { getTaskStatusMeta, isActiveTaskStatus, normalizeTaskStatus, taskDetailHref } from '#lib/webui/tasks.ts';
import { getTaskFailureCause } from '#lib/webui/task-failure.ts';
import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
import {
	describeNodeObservation,
	formatAgeSeconds,
	observationAgeSecondsAt
} from '#lib/webui/freshness.ts';

// ------------------------------------------------------------------
// Overview model types
// ------------------------------------------------------------------

export type OverviewAlert = {
	alert_id?: string;
	summary: string;
	scope: string;
	severity?: string | null;
	source?: string;
	target_kind?: string | null;
	target_id?: string | null;
};

export type OverviewTask = {
	task_id: string;
	status: string;
	summary: string;
	resource_kind: string;
	resource_id: string;
	operation: string;
	started_unix_ms: number;
	/** #502: the journaled terminal-failure cause — null until a failure records it. */
	error_code?: string | null;
	error_message?: string | null;
};

export type OverviewLoadMeta = {
	lastSuccessAt: number | null;
	lastAttemptAt: number | null;
	stale: boolean;
	failed: boolean;
	error: string | null;
};

export type OverviewModel = {
	clusters_total: number;
	clusters_healthy: number;
	clusters_degraded: number;
	nodes_total: number;
	nodes_degraded: number;
	vms_running: number;
	/** #799: control-plane desired-Running projection (not an observation). */
	vms_desired_running: number;
	/** #799: VMs an agent actually observed as Running. */
	vms_observed_running: number;
	/** #799: live VMs with a real (non-Unknown) observation. */
	vms_observed_known: number;
	/** #799: live VMs without an observation (`vms_total - known`). */
	vms_observed_unknown: number;
	vms_total: number;
	active_tasks: number;
	unresolved_alerts: number;
	maintenance_nodes: number;
	capacity_hotspots: number;
	alerts: OverviewAlert[];
	recent_tasks: OverviewTask[];
	state: 'ready' | 'loading' | 'empty' | 'error';
};

const EMPTY_OVERVIEW: Omit<OverviewModel, 'state'> = {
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

export function createOverview(state: OverviewModel['state']): OverviewModel {
	return { ...EMPTY_OVERVIEW, state };
}

export function toOverviewModel(res: OverviewResponse): OverviewModel {
	const model: OverviewModel = {
		clusters_total: res.clusters_total ?? 0,
		clusters_healthy: res.clusters_healthy ?? 0,
		clusters_degraded: res.clusters_degraded ?? 0,
		nodes_total: res.nodes_total ?? 0,
		nodes_degraded: res.nodes_degraded ?? 0,
		vms_running: res.vms_running ?? 0,
		vms_desired_running: res.vms_desired_running ?? 0,
		vms_observed_running: res.vms_observed_running ?? 0,
		vms_observed_known: res.vms_observed_known ?? 0,
		vms_observed_unknown: res.vms_observed_unknown ?? 0,
		vms_total: res.vms_total ?? 0,
		active_tasks: res.active_tasks ?? 0,
		unresolved_alerts: res.unresolved_alerts ?? 0,
		maintenance_nodes: res.maintenance_nodes ?? 0,
		capacity_hotspots: res.capacity_hotspots ?? 0,
		alerts: (res.alerts ?? []).map((alert) => ({
			...(alert.alert_id ? { alert_id: alert.alert_id } : {}),
			summary: alert.summary,
			scope: alert.scope,
			severity: alert.severity ?? undefined,
			...(alert.source ? { source: alert.source } : {}),
			...(alert.target_kind ? { target_kind: alert.target_kind } : {}),
			...(alert.target_id ? { target_id: alert.target_id } : {})
		})),
		recent_tasks: (res.recent_tasks ?? []).map((task) => ({
			task_id: task.task_id,
			status: task.status,
			summary: task.summary,
			resource_kind: task.resource_kind,
			resource_id: task.resource_id,
			operation: task.operation,
			started_unix_ms: task.started_unix_ms,
			error_code: task.error_code ?? null,
			error_message: task.error_message ?? null
		})),
		state: 'ready'
	};

	const hasData =
		model.clusters_total > 0 ||
		model.nodes_total > 0 ||
		model.vms_total > 0 ||
		model.active_tasks > 0 ||
		model.unresolved_alerts > 0 ||
		model.alerts.length > 0 ||
		model.recent_tasks.length > 0;

	if (!hasData) {
		model.state = 'empty';
	}

	return model;
}

// ------------------------------------------------------------------
// Panel helpers
// ------------------------------------------------------------------

export type PanelId = 'briefing' | 'attention' | 'pipeline' | 'capacity' | 'topology';

export const dashboardPanelStorageKey = 'chv.fleet-overview.panels.v1';

export const defaultPanelState: Record<PanelId, boolean> = {
	briefing: true,
	attention: true,
	pipeline: true,
	capacity: true,
	topology: true
};

export const defaultPanelCollapsedState: Record<PanelId, boolean> = {
	briefing: false,
	attention: false,
	pipeline: false,
	capacity: false,
	topology: true
};

export const dashboardPanels: { id: PanelId; label: string }[] = [
	{ id: 'attention', label: 'Needs attention' },
	{ id: 'pipeline', label: 'Active changes' },
	{ id: 'briefing', label: 'Summary' },
	{ id: 'capacity', label: 'Capacity' },
	{ id: 'topology', label: 'Topology' }
];

export interface PanelPreferences {
	visible: Record<PanelId, boolean>;
	collapsed: Record<PanelId, boolean>;
}

/** Normalize stored panel preferences, preserving unknown/new panel defaults. */
export function normalizePanelPreferences(raw: unknown): PanelPreferences {
	const visible = { ...defaultPanelState };
	const collapsed = { ...defaultPanelCollapsedState };
	if (!raw || typeof raw !== 'object') return { visible, collapsed };
	const record = raw as {
		visible?: Partial<Record<PanelId, unknown>>;
		collapsed?: Partial<Record<PanelId, unknown>>;
	};
	for (const panel of dashboardPanels) {
		const visibleValue = record.visible?.[panel.id];
		if (typeof visibleValue === 'boolean') visible[panel.id] = visibleValue;
		const collapsedValue = record.collapsed?.[panel.id];
		if (typeof collapsedValue === 'boolean') collapsed[panel.id] = collapsedValue;
	}
	// Visibility and collapse are independent controls: a panel may stay
	// collapsed across hide/show cycles, and topology starts collapsed.
	return { visible, collapsed };
}

// ------------------------------------------------------------------
// Display helpers
// ------------------------------------------------------------------

export interface RecentTaskViewModel {
	task_id: string;
	operation: string;
	summary: string;
	status: string;
	resource_kind: string;
	resource_id: string;
	started_at: string;
	tone: ShellTone;
	/** #502: the journaled terminal-failure cause — null until a failure records it. */
	error_code?: string | null;
	error_message?: string | null;
}

export function formatRecentTasks(tasks: OverviewTask[]): RecentTaskViewModel[] {
	return tasks.map((t) => {
		const meta = getTaskStatusMeta(t.status);
		return {
			task_id: t.task_id,
			operation: t.operation,
			summary: t.summary,
			status: t.status,
			resource_kind: t.resource_kind,
			resource_id: t.resource_id,
			started_at: new Date(t.started_unix_ms).toLocaleTimeString([], {
				hour: '2-digit',
				minute: '2-digit'
			}),
			tone: meta.tone as ShellTone,
			// #502: the journaled terminal-failure cause, passed through
			// for TaskTimeline's cause rendering (never fabricated).
			error_code: t.error_code ?? null,
			error_message: t.error_message ?? null
		};
	});
}

export function getActiveTopologyResourceIds(tasks: RecentTaskViewModel[]): string[] {
	return tasks
		.filter((task) => isActiveTaskStatus(task.status))
		.map((task) => task.resource_id)
		.filter(Boolean);
}

export interface FleetBriefingItem {
	label: string;
	value: string;
	note: string;
}

/** Truthful scope of the host rows supplied to briefing/capacity helpers. */
export interface HostInventoryScope {
	loaded: number;
	total: number | null;
	complete: boolean;
	error?: string | null;
}

export function buildFleetBriefing(
	overview: OverviewModel,
	nodes: NodeWithResources[],
	vms: VM[],
	nowMs: number = Date.now(),
	acquisitionStale = false,
	hostScope?: HostInventoryScope
): FleetBriefingItem[] {
	const observations = nodes.map((node) => ({
		observation: describeNodeObservation(
			{
				evidence_age_seconds: node.observation_age_seconds ?? null,
				inventory_age_seconds: node.inventory_age_seconds ?? null
			},
			nowMs,
			node.metadata_received_at_ms
		),
		unobserved:
			node.observation_age_seconds === null || node.observation_age_seconds === undefined
	}));
	const staleNodes = observations.filter(({ observation }) => observation.stale).length;
	const agingNodes = observations.filter(
		({ observation }) => !observation.stale && observation.level === 'aging'
	).length;
	const unobservedNodes = observations.filter(({ unobserved }) => unobserved).length;
	let hostNote: string;
	if (acquisitionStale) {
		if (nodes.length === 0) {
			hostNote = 'Host observations unavailable while refresh is unavailable';
		} else if (staleNodes > 0) {
			hostNote = `${staleNodes} hosts have stale observations while refresh is unavailable`;
		} else if (agingNodes > 0) {
			hostNote = `${agingNodes} hosts have aging observations while refresh is unavailable`;
		} else {
			hostNote = 'Host observations may be stale while refresh is unavailable';
		}
	} else if (overview.nodes_degraded > 0) {
		hostNote = `${overview.nodes_degraded} hosts need review`;
	} else if (staleNodes > 0) {
		hostNote = `${staleNodes} hosts have stale observations`;
	} else if (agingNodes > 0) {
		hostNote = `${agingNodes} hosts have aging observations`;
	} else if (unobservedNodes > 0) {
		hostNote = `${unobservedNodes} hosts have no observation age`;
	} else if (nodes.length === 0) {
		hostNote = 'No hosts reported';
	} else {
		hostNote = 'Host observations are fresh';
	}
	if (hostScope && !hostScope.complete) {
		const loaded = hostScope.loaded ?? nodes.length;
		const total = hostScope.total ?? loaded;
		const detail = hostScope.error ? ` (${hostScope.error})` : '';
		hostNote = `${hostNote} · Partial host inventory: ${loaded} of ${total} hosts loaded${detail}`;
	}

	return [
		{
			label: 'Host reporting',
			value: `${overview.nodes_total || hostScope?.total || nodes.length} hosts`,
			note: hostNote
		},
		{
			label: 'Instance state',
			value: `Observed: ${overview.vms_observed_running} running of ${overview.vms_total || vms.length} · Desired: ${overview.vms_desired_running} running`,
			note:
				overview.unresolved_alerts > 0
					? `${overview.unresolved_alerts} unresolved alerts`
					: overview.vms_observed_unknown > 0
						? `${overview.vms_observed_unknown} instances without an observation`
						: 'No blocking instance alerts'
		},
		{
			label: 'Active tasks',
			value: `${overview.active_tasks || 0} active tasks`,
			note:
				overview.recent_tasks.length > 0
					? `Latest task: ${overview.recent_tasks[0].operation}`
					: 'No recent tasks'
		}
	];
}

// ------------------------------------------------------------------
// Overview metric provenance
// ------------------------------------------------------------------

export interface OverviewMetric {
	id: string;
	label: string;
	value: number;
	unit?: string;
	color: 'primary' | 'accent' | 'success' | 'danger' | 'neutral' | 'warning';
	scope: string;
	note: string;
}

/**
 * Global overview counts with explicit desired/observed and missing-observation
 * provenance. The overview API's counts are fleet-wide, never filtered/page
 * counts (inventory pages label their own page counts separately).
 */
export function buildOverviewMetrics(overview: OverviewModel): OverviewMetric[] {
	return [
		{
			id: 'hosts',
			label: 'Hosts',
			value: overview.nodes_total,
			color: 'primary',
			scope: 'Global · all hosts',
			note:
				overview.nodes_degraded > 0
					? `${overview.nodes_degraded} degraded · source: overview API`
					: 'Source: overview API'
		},
		{
			id: 'observed-running',
			label: 'Observed Running',
			value: overview.vms_observed_running,
			unit: `of ${overview.vms_total} instances`,
			color: 'accent',
			scope: 'Observed · Global',
			note:
				overview.vms_observed_unknown > 0
					? `Agent-reported observation · ${overview.vms_observed_unknown} without an observation`
					: 'Agent-reported runtime observation'
		},
		{
			id: 'desired-running',
			label: 'Desired Running',
			value: overview.vms_desired_running,
			unit: `of ${overview.vms_total} instances`,
			color: 'primary',
			scope: 'Desired · Global',
			note: 'Control-plane desired projection, not an observation'
		},
		{
			id: 'unobserved',
			label: 'Without Observation',
			value: overview.vms_observed_unknown,
			unit: `of ${overview.vms_total} instances`,
			color: overview.vms_observed_unknown > 0 ? 'warning' : 'neutral',
			scope: 'Observed · Global',
			note:
				overview.vms_observed_unknown > 0
					? 'Missing telemetry: no agent observation reported'
					: 'All instances have an observation'
		}
	];
}

export interface ActiveChangesSummary {
	activeTotal: number;
	recentShown: number;
	recentTotal: number;
	scopeLabel: string;
	source: string;
}

/**
 * Label the global active-task count separately from the recent-task rows
 * shown on the overview panel; the panel is never a filtered inventory count.
 */
export function buildActiveChangesSummary(
	overview: OverviewModel,
	recentShown: number,
	recentLimit = 4
): ActiveChangesSummary {
	const recentTotal = overview.recent_tasks.length;
	return {
		activeTotal: overview.active_tasks,
		recentShown: Math.min(recentShown, recentLimit, recentTotal),
		recentTotal,
		scopeLabel: 'Global fleet count',
		source: 'overview API · recent operations are not filtered'
	};
}

// ------------------------------------------------------------------
// Capacity / allocation provenance
// ------------------------------------------------------------------

export const CAPACITY_PRESSURE_WARNING_RATIO = 0.8;
export const CAPACITY_PRESSURE_CRITICAL_RATIO = 0.9;

export type CapacityPressureLevel = 'normal' | 'warning' | 'critical' | 'unknown';

export interface CapacityPressure {
	level: CapacityPressureLevel;
	ratio: number | null;
}

/**
 * Classify committed allocation against reported capacity. This is placement
 * allocation — not live utilization — and missing/invalid values stay unknown.
 */
export function classifyCapacityPressure(
	committed: number | null | undefined,
	total: number | null | undefined
): CapacityPressure {
	if (
		committed === null ||
		committed === undefined ||
		total === null ||
		total === undefined ||
		!Number.isFinite(committed) ||
		!Number.isFinite(total) ||
		committed < 0 ||
		total <= 0
	) {
		return { level: 'unknown', ratio: null };
	}
	const ratio = committed / total;
	if (ratio >= CAPACITY_PRESSURE_CRITICAL_RATIO) return { level: 'critical', ratio };
	if (ratio >= CAPACITY_PRESSURE_WARNING_RATIO) return { level: 'warning', ratio };
	return { level: 'normal', ratio };
}

export interface CapacityHotspot {
	id: string;
	nodeId: string;
	nodeName: string;
	resource: 'cpu' | 'memory';
	committed: number;
	total: number;
	ratio: number;
	level: 'warning' | 'critical';
	sampleAgeSeconds: number | null;
	label: string;
	detail: string;
}

export interface CapacityCard {
	id: 'cpu-allocation' | 'memory-allocation';
	label: string;
	value: string;
	unit: string;
	ratio: number | null;
	ratioLabel: string;
	level: CapacityPressureLevel;
	sampleAgeSeconds: number | null;
	sampleAgeLabel: string;
	source: string;
	detail: string;
	missingHosts: number;
	missingTelemetry: boolean;
}

export interface CapacityOverview {
	cards: CapacityCard[];
	hotspots: CapacityHotspot[];
	reportingHosts: number;
	totalHosts: number;
	missingHosts: number;
	utilizationStatus: 'not_reported';
	scopeLabel: string;
	scopeComplete: boolean;
}

function finiteNumber(value: unknown): number | null {
	return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function placementAgeSeconds(
	node: NodeWithResources,
	nowMs: number
): number | null {
	const placement = node.placement ?? null;
	return observationAgeSecondsAt(
		placement?.evidence_age_seconds ?? node.observation_age_seconds,
		node.metadata_received_at_ms,
		nowMs
	);
}

function formatPercent(ratio: number | null): string {
	if (ratio === null || !Number.isFinite(ratio)) return 'Not reported';
	return `${(ratio * 100).toFixed(1)}%`;
}

function formatCount(value: number): string {
	return new Intl.NumberFormat('en-US').format(value);
}

/**
 * Build capacity/allocation cards from the node placement projection. The
 * projection reports host capacity and committed allocation only; live
 * utilization is not part of the overview contract and is explicitly marked
 * missing rather than inferred.
 */
export function buildCapacityOverview(
	nodes: NodeWithResources[],
	nowMs: number = Date.now(),
	hostScope?: HostInventoryScope
): CapacityOverview {
	let cpuCommitted = 0;
	let cpuTotal = 0;
	let cpuReported = false;
	let cpuMissing = 0;
	const cpuMissingNodeIds = new Set<string>();
	let memoryCommitted = 0;
	let memoryTotal = 0;
	let memoryReported = false;
	let memoryMissing = 0;
	const memoryMissingNodeIds = new Set<string>();
	let reportingHosts = 0;
	let cpuOldestSampleAge: number | null = null;
	let memoryOldestSampleAge: number | null = null;
	const hotspots: CapacityHotspot[] = [];

	const noteAge = (current: number | null, age: number | null): number | null => {
		if (age === null) return current;
		return current === null ? age : Math.max(current, age);
	};

	for (const node of nodes) {
		const placement = node.placement ?? null;
		const age = placementAgeSeconds(node, nowMs);

		const cpuThreads = finiteNumber(placement?.cpu_threads);
		const cpuAllocated = finiteNumber(placement?.cpu_committed);
		const memTotal = finiteNumber(placement?.memory_bytes);
		const memAllocated = finiteNumber(placement?.memory_committed);
		let nodeReported = false;

		if (cpuThreads !== null && cpuThreads > 0 && cpuAllocated !== null && cpuAllocated >= 0) {
			cpuReported = true;
			nodeReported = true;
			cpuTotal += cpuThreads;
			cpuCommitted += cpuAllocated;
			cpuOldestSampleAge = noteAge(cpuOldestSampleAge, age);
			const pressure = classifyCapacityPressure(cpuAllocated, cpuThreads);
			if (pressure.level === 'warning' || pressure.level === 'critical') {
				hotspots.push({
					id: `capacity:cpu:${node.id}`,
					nodeId: node.id,
					nodeName: node.name,
					resource: 'cpu',
					committed: cpuAllocated,
					total: cpuThreads,
					ratio: pressure.ratio ?? 0,
					level: pressure.level,
					sampleAgeSeconds: age,
					label: 'CPU allocation',
					detail: `${formatCount(cpuAllocated)} / ${formatCount(cpuThreads)} threads committed (${formatPercent(pressure.ratio)}; not live utilization)`
				});
			}
		} else {
			cpuMissing += 1;
			cpuMissingNodeIds.add(node.id);
		}

		if (memTotal !== null && memTotal > 0 && memAllocated !== null && memAllocated >= 0) {
			memoryReported = true;
			nodeReported = true;
			memoryTotal += memTotal;
			memoryCommitted += memAllocated;
			memoryOldestSampleAge = noteAge(memoryOldestSampleAge, age);
			const pressure = classifyCapacityPressure(memAllocated, memTotal);
			if (pressure.level === 'warning' || pressure.level === 'critical') {
				hotspots.push({
					id: `capacity:memory:${node.id}`,
					nodeId: node.id,
					nodeName: node.name,
					resource: 'memory',
					committed: memAllocated,
					total: memTotal,
					ratio: pressure.ratio ?? 0,
					level: pressure.level,
					sampleAgeSeconds: age,
					label: 'Memory allocation',
					detail: `${formatBytes(memAllocated)} / ${formatBytes(memTotal)} committed (${formatPercent(pressure.ratio)}; not live utilization)`
				});
			}
		} else {
			memoryMissing += 1;
			memoryMissingNodeIds.add(node.id);
		}

		if (nodeReported) reportingHosts += 1;
	}

	const source = 'Node placement projection (control-plane reported allocation)';
	const sampleAgeText = (age: number | null): string =>
		age === null ? 'Sample age: not reported' : `Sample age: ${formatAgeSeconds(age)}`;
	const utilizationNote = 'Live utilization telemetry: not reported by the overview contract.';

	const cpuLevel = classifyCapacityPressure(
		cpuReported ? cpuCommitted : null,
		cpuReported ? cpuTotal : null
	);
	const memoryLevel = classifyCapacityPressure(
		memoryReported ? memoryCommitted : null,
		memoryReported ? memoryTotal : null
	);

	const cards: CapacityCard[] = [
		{
			id: 'cpu-allocation',
			label: 'CPU allocation',
			value: cpuReported
				? `${formatCount(cpuCommitted)} / ${formatCount(cpuTotal)} threads`
				: 'Not reported',
			unit: 'committed / total threads',
			ratio: cpuLevel.ratio,
			ratioLabel: cpuReported
				? `${formatPercent(cpuLevel.ratio)} committed · ${cpuLevel.level}`
				: 'Missing telemetry',
			level: cpuLevel.level,
			sampleAgeSeconds: cpuOldestSampleAge,
			sampleAgeLabel: sampleAgeText(cpuOldestSampleAge),
			source,
			detail: cpuReported
				? `Committed allocation, not live utilization. ${utilizationNote}${cpuMissing > 0 ? ` ${cpuMissing} of ${nodes.length} hosts have no CPU placement capacity report.` : ''}`
				: `Missing telemetry: no host placement CPU capacity report was supplied. ${utilizationNote}`,
			missingHosts: cpuMissing,
			missingTelemetry: !cpuReported
		},
		{
			id: 'memory-allocation',
			label: 'Memory allocation',
			value: memoryReported
				? `${formatBytes(memoryCommitted)} / ${formatBytes(memoryTotal)}`
				: 'Not reported',
			unit: 'committed / total memory',
			ratio: memoryLevel.ratio,
			ratioLabel: memoryReported
				? `${formatPercent(memoryLevel.ratio)} committed · ${memoryLevel.level}`
				: 'Missing telemetry',
			level: memoryLevel.level,
			sampleAgeSeconds: memoryOldestSampleAge,
			sampleAgeLabel: sampleAgeText(memoryOldestSampleAge),
			source,
			detail: memoryReported
				? `Committed allocation, not live utilization. ${utilizationNote}${memoryMissing > 0 ? ` ${memoryMissing} of ${nodes.length} hosts have no memory placement capacity report.` : ''}`
				: `Missing telemetry: no host placement memory capacity report was supplied. ${utilizationNote}`,
			missingHosts: memoryMissing,
			missingTelemetry: !memoryReported
		}
	];

	const missingHostIds = new Set([...cpuMissingNodeIds, ...memoryMissingNodeIds]);
	const loadedHosts = nodes.length;
	const scopeComplete = hostScope?.complete ?? true;
	const fleetTotal = hostScope?.total ?? loadedHosts;
	const hostWord = loadedHosts === 1 ? 'host' : 'hosts';
	const scopeLabel = scopeComplete
		? `Global fleet allocation · ${reportingHosts} of ${loadedHosts} ${hostWord} reporting capacity`
		: `Partial host inventory · ${reportingHosts} of ${loadedHosts} loaded ${hostWord} reporting capacity · ${loadedHosts} of ${fleetTotal} fleet hosts loaded${hostScope?.error ? ` (${hostScope.error})` : ''}`;
	return {
		cards,
		hotspots,
		reportingHosts,
		totalHosts: loadedHosts,
		missingHosts: missingHostIds.size,
		utilizationStatus: 'not_reported',
		scopeLabel,
		scopeComplete
	};
}

// ------------------------------------------------------------------
// Actionable attention items
// ------------------------------------------------------------------

export type AttentionItemKind =
	| 'failed-operation'
	| 'operational-alert'
	| 'incident'
	| 'freshness'
	| 'capacity';
export type AttentionSeverity = 'critical' | 'warning' | 'info';

export interface AttentionLink {
	label: string;
	href: string;
}

export interface AttentionItem {
	id: string;
	kind: AttentionItemKind;
	severity: AttentionSeverity;
	title: string;
	detail: string;
	meta: string;
	links: AttentionLink[];
	count: number;
	grouped: boolean;
	targetKind?: string;
	targetId?: string;
	incidentId?: string | null;
	taskId?: string | null;
}

export type TriageFetchState = 'idle' | 'loading' | 'ready' | 'error';

/** True when the overview response itself carries any alert summary signal. */
export function hasOverviewAlertFallback(overview: OverviewModel): boolean {
	return Math.max(0, overview.unresolved_alerts || 0) > 0 || overview.alerts.length > 0;
}

export interface IncidentStatusCopyInput {
	overview: OverviewModel;
	incidentsState?: TriageFetchState;
	incidentsStale?: boolean;
	incidentsLoaded?: boolean;
	incidentsCount?: number;
}

/**
 * Screen-reader/status copy for dashboard incident acquisition. Derived from
 * the actual overview fallback availability so a zero-alert overview never
 * claims an alert summary is shown.
 */
export function buildIncidentStatusText(input: IncidentStatusCopyInput): string {
	const state = input.incidentsState ?? 'idle';
	if (state !== 'loading' && state !== 'error') return '';
	const fallbackAvailable = hasOverviewAlertFallback(input.overview);
	const count = input.incidentsCount ?? 0;
	if (state === 'loading') {
		if (count > 0) return 'Refreshing incident details; showing retained incident details.';
		if (fallbackAvailable) return 'Incident details loading; overview alert summary shown.';
		return input.incidentsLoaded
			? 'Refreshing incident details; no current incident details are available.'
			: 'Loading incident details.';
	}
	const stale = input.incidentsStale === true;
	if (count > 0) {
		return stale
			? 'Incident refresh failed; showing last successfully loaded incident details (stale).'
			: 'Incident detail request failed; showing retained incident details.';
	}
	if (fallbackAvailable) {
		return stale
			? 'Incident refresh failed; showing overview alert summary fallback (stale).'
			: 'Incident details could not be loaded; overview alert summary is shown instead.';
	}
	return stale
		? 'Incident details could not be refreshed and no overview alert summary is available (stale).'
		: 'Incident details could not be loaded and no overview alert summary is available.';
}

export interface BuildAttentionInput {
	overview: OverviewModel;
	nodes: NodeWithResources[];
	incidents?: Incident[];
	incidentsTotal?: number;
	incidentsState?: TriageFetchState;
	incidentsStale?: boolean;
	incidentsLoaded?: boolean;
	failureTasks?: TaskListItem[];
	failureTasksTotal?: number;
	failureTasksState?: TriageFetchState;
	failureTasksStale?: boolean;
	failureTasksLoaded?: boolean;
	failureTasksPartial?: boolean;
	failureTasksFailedStatuses?: string[];
	nowMs?: number;
	acquisitionStale?: boolean;
	liveDegraded?: boolean;
	liveLabel?: string;
	authExpired?: boolean;
	capacity?: CapacityOverview;
}

const SEVERITY_ORDER: Record<AttentionSeverity, number> = {
	critical: 0,
	warning: 1,
	info: 2
};

const KIND_ORDER: Record<AttentionItemKind, number> = {
	'failed-operation': 0,
	'operational-alert': 1,
	incident: 2,
	freshness: 3,
	capacity: 4
};

export function resourceHref(kind: string, id: string): string | null {
	const trimmedId = id?.trim();
	if (!trimmedId) return null;
	const normalized = (kind ?? '').trim().toLowerCase();
	if (normalized.includes('vm')) return `/vms/${encodeURIComponent(trimmedId)}`;
	if (normalized.includes('volume')) return `/volumes/${encodeURIComponent(trimmedId)}`;
	if (normalized.includes('network')) return `/networks/${encodeURIComponent(trimmedId)}`;
	if (normalized.includes('node') || normalized.includes('host')) {
		return `/nodes/${encodeURIComponent(trimmedId)}`;
	}
	return null;
}

function resourceLabel(kind: string): string {
	const normalized = (kind ?? '').trim().toLowerCase();
	if (normalized.includes('vm')) return 'instance';
	if (normalized.includes('volume')) return 'volume';
	if (normalized.includes('network')) return 'network';
	if (normalized.includes('node') || normalized.includes('host')) return 'host';
	return normalized || 'resource';
}

function alertSeverity(severity: string | null | undefined): AttentionSeverity {
	if (severity === 'critical' || severity === 'warning' || severity === 'info') return severity;
	return 'warning';
}

/**
 * Normalize a raw alert severity for identity comparison only. Unknown,
 * missing, or non-canonical values return null so they never collapse into
 * the rendering fallback severity (`warning`).
 */
function normalizeAlertSeverityIdentity(
	severity: string | null | undefined
): 'critical' | 'warning' | 'info' | null {
	const normalized = (severity ?? '').trim().toLowerCase();
	if (normalized === 'critical' || normalized === 'warning' || normalized === 'info') {
		return normalized;
	}
	return null;
}

export function failedTaskFilterHref(status: string | null | undefined): string {
	const key = normalizeTaskStatus(status ?? undefined);
	if (key === 'failed') return '/tasks?status=failed';
	if (key === 'rejected') return '/tasks?status=rejected';
	if (key === 'conflict') return '/tasks?status=conflict';
	return '/tasks';
}

function normalizeAlertText(value: string | null | undefined): string {
	return (value ?? '').trim().toLowerCase().replace(/\s+/g, ' ');
}

function alertTarget(
	alert: OverviewAlert,
	nodes: NodeWithResources[]
): { kind: string; id: string } | null {
	const kind = alert.target_kind?.trim();
	const id = alert.target_id?.trim();
	if (kind && id) return { kind, id };
	const scope = alert.scope?.trim();
	if (!scope || scope.toLowerCase() === 'cluster') return null;
	const node = nodes.find(
		(candidate) =>
			candidate.id === scope || candidate.name === scope || candidate.hostname === scope
	);
	return node ? { kind: 'node', id: node.id } : null;
}

function addAlertItems(
	items: AttentionItem[],
	overview: OverviewModel,
	input: BuildAttentionInput,
	activeIncidents: Incident[]
): void {
	const rawRows = overview.alerts.length;
	const unresolved = Math.max(0, overview.unresolved_alerts || 0);
	const totalSignals = Math.max(unresolved, rawRows);
	const omitted = Math.max(0, totalSignals - rawRows);
	const alertTargetsCompatible = (alert: OverviewAlert, incident: Incident): boolean => {
		const alertKind = alert.target_kind?.trim();
		const alertId = alert.target_id?.trim();
		if (!alertKind && !alertId) return true;
		const incidentKind = incident.target_kind?.trim();
		const incidentId = incident.target_id?.trim();
		if (alertKind) {
			if (!incidentKind || alertKind.toLowerCase() !== incidentKind.toLowerCase()) return false;
		}
		if (alertId) {
			if (!incidentId || alertId !== incidentId) return false;
		}
		return true;
	};
	const isRepresentedByIncident = (alert: OverviewAlert): boolean => {
		const source = (alert.source ?? '').trim().toLowerCase();
		// An explicitly operational alert is independent even when its text
		// or id resembles a monitoring incident signal.
		if (source === 'operational') return false;
		const id = alert.alert_id?.trim();
		if (id) {
			// Explicit ids are conservative: never fall back to content matching
			// when an overview row names a different or incompatible alert.
			return activeIncidents.some(
				(incident) =>
					incident.alert_id?.trim() === id && alertTargetsCompatible(alert, incident)
			);
		}
		// Ambiguous legacy rows (no alert_id and no explicit monitoring source)
		// stay independent so they are not silently folded into an incident.
		if (source !== 'monitoring') return false;
		const targetKind = alert.target_kind?.trim();
		const targetId = alert.target_id?.trim();
		if (!targetKind || !targetId) return false;
		const text = normalizeAlertText(alert.summary);
		if (!text) return false;
		const severity = normalizeAlertSeverityIdentity(alert.severity);
		if (!severity) return false;
		return activeIncidents.some((incident) => {
			const incidentKind = incident.target_kind?.trim();
			const incidentId = incident.target_id?.trim();
			if (!incidentKind || !incidentId) return false;
			const incidentSeverity = normalizeAlertSeverityIdentity(incident.severity);
			if (!incidentSeverity || incidentSeverity !== severity) return false;
			return (
				incidentKind.toLowerCase() === targetKind.toLowerCase() &&
				incidentId === targetId &&
				normalizeAlertText(incident.message) === text
			);
		});
	};
	const nonRepresented = overview.alerts.filter((alert) => !isRepresentedByIncident(alert));
	const matchedRows = rawRows - nonRepresented.length;
	const visibilityNote =
		totalSignals > 0
			? matchedRows > 0
				? `Showing ${rawRows} overview alert rows of ${totalSignals} unresolved alerts · ${matchedRows} matched monitoring incident${matchedRows === 1 ? '' : 's'}${
						omitted > 0 ? ` · ${omitted} not included in overview alert rows` : ''
					}`
				: `Showing ${rawRows} of ${totalSignals} unresolved alerts${
						omitted > 0 ? ` · ${omitted} not included in overview alert rows` : ''
					}`
			: null;
	const hasActiveIncidents = activeIncidents.length > 0;
	const fallbackAvailable = hasOverviewAlertFallback(overview);
	const stateNote =
		input.incidentsState === 'loading'
			? hasActiveIncidents
				? 'Refreshing incident details; showing retained incident details'
				: fallbackAvailable
					? 'Incident details loading; overview alert summary shown'
					: input.incidentsLoaded
						? 'Refreshing incident details; no current incident details are available'
						: 'Loading incident details'
			: input.incidentsState === 'error'
				? hasActiveIncidents
					? input.incidentsStale
						? 'Stale: incident refresh failed; showing retained incident details'
						: 'Incident detail request failed; showing retained incident details'
					: fallbackAvailable
						? input.incidentsStale
							? 'Stale: incident refresh failed; showing overview alert summary'
							: 'Incident detail request failed; showing overview alert summary'
						: null
				: null;
	const grouped = new Map<string, OverviewAlert[]>();
	for (const alert of nonRepresented) {
		const source = (alert.source ?? '').trim().toLowerCase() || 'overview';
		// Group only genuinely identical rows: the same alert_id with
		// conflicting targets, summaries, severities, or scopes stays
		// independent so no target link or provenance is lost.
		const key = [
			source,
			alert.alert_id?.trim() ?? '',
			alert.target_kind?.trim().toLowerCase() ?? '',
			alert.target_id?.trim() ?? '',
			normalizeAlertText(alert.summary),
			(alert.severity ?? '').trim().toLowerCase(),
			(alert.scope ?? '').trim().toLowerCase()
		]
			.map((part) => encodeURIComponent(part))
			.join(':');
		const existing = grouped.get(key);
		if (existing) existing.push(alert);
		else grouped.set(key, [alert]);
	}
	for (const [key, alerts] of grouped) {
		const first = alerts[0];
		const source = (first.source ?? '').trim().toLowerCase();
		const operational = source === 'operational';
		const target = alertTarget(first, input.nodes);
		const links: AttentionLink[] = [];
		if (target) {
			const href = targetHref(target.kind, target.id);
			if (href && href !== '#') {
				links.push({
					label: `Open ${resourceLabel(target.kind)} ${target.id}`,
					href
				});
			}
		}
		if (operational) {
			links.push({ label: 'Open alert center', href: '/alerts' });
			links.push({ label: 'Review events', href: '/events' });
		} else {
			links.push({ label: 'Open incidents', href: '/alerts?tab=incidents' });
		}
		const sourceMeta = operational
			? 'Source: operational alert · overview API'
			: source && source !== 'overview'
				? `Source: ${source} alert · overview API`
				: 'source: overview alerts';
		const baseMeta =
			alerts.length > 1
				? `${alerts.length} duplicate signals grouped · scope ${first.scope}${
						operational || (source && source !== 'overview') ? ` · ${sourceMeta}` : ''
					}`
				: `Scope: ${first.scope} · ${sourceMeta}`;
		items.push({
			id: `alert:${key}`,
			kind: operational ? 'operational-alert' : 'incident',
			severity: alertSeverity(first.severity),
			title: first.summary,
			detail: operational
				? `Unresolved operational alert reported on ${first.scope}. Review events or open the affected resource for details.`
				: `Unresolved alert reported on ${first.scope}. Open incident context for details.`,
			meta: [baseMeta, visibilityNote, stateNote].filter(Boolean).join(' · '),
			links,
			count: alerts.length,
			grouped: alerts.length > 1,
			targetKind: target?.kind,
			targetId: target?.id,
			incidentId: operational ? null : (first.alert_id ?? null)
		});
	}
	if (grouped.size === 0 && unresolved > 0 && activeIncidents.length === 0) {
		items.push({
			id: 'alert:unresolved-summary',
			kind: 'incident',
			severity: 'warning',
			title: `${unresolved} unresolved incident${unresolved === 1 ? '' : 's'} reported`,
			detail: 'Incident detail rows were not supplied on this response; open Alerts for incident context.',
			meta: [
				`Count: ${unresolved}`,
				'source: overview API',
				visibilityNote,
				stateNote
			]
				.filter(Boolean)
				.join(' · '),
			links: [{ label: 'Open incidents', href: '/alerts?tab=incidents' }],
			count: unresolved,
			grouped: false,
			incidentId: null
		});
	} else if (
		grouped.size === 0 &&
		unresolved > 0 &&
		activeIncidents.length > 0 &&
		rawRows === 0 &&
		unresolved !== activeIncidents.length
	) {
		items.push({
			id: 'alert:overview-unresolved-mismatch',
			kind: 'incident',
			severity: 'warning',
			title: `Overview reports ${unresolved} unresolved alert${unresolved === 1 ? '' : 's'} (no overview alert rows supplied)`,
			detail: `Monitoring incident rows loaded: ${activeIncidents.length}. The overview unresolved alert total differs from loaded monitoring incident rows.`,
			meta: [
				`Count: ${unresolved}`,
				'source: overview API',
				`Supplied alert rows: ${rawRows}`,
				`Monitoring incidents loaded: ${activeIncidents.length}`
			].join(' · '),
			links: [{ label: 'Open incidents', href: '/alerts?tab=incidents' }],
			count: unresolved,
			grouped: false,
			incidentId: null
		});
	} else if (
		grouped.size === 0 &&
		unresolved > 0 &&
		activeIncidents.length > 0 &&
		rawRows > 0 &&
		omitted > 0
	) {
		items.push({
			id: 'alert:overview-omitted',
			kind: 'incident',
			severity: 'warning',
			title: `${omitted} additional unresolved alert${omitted === 1 ? '' : 's'} not included in overview rows`,
			detail: `The overview reports ${totalSignals} unresolved alerts but supplied ${rawRows} rows; ${matchedRows} matched loaded monitoring incidents.`,
			meta: [
				`Showing ${rawRows} of ${totalSignals} unresolved alerts`,
				`${omitted} not included in overview alert rows`,
				'source: overview API'
			].join(' · '),
			links: [{ label: 'Open incidents', href: '/alerts?tab=incidents' }],
			count: omitted,
			grouped: false,
			incidentId: null
		});
	} else if (
		grouped.size === 0 &&
		unresolved > 0 &&
		activeIncidents.length > 0 &&
		rawRows > 0 &&
		unresolved !== activeIncidents.length
	) {
		items.push({
			id: 'alert:overview-unresolved-mismatch',
			kind: 'incident',
			severity: 'warning',
			title: `Overview reports ${unresolved} unresolved alert${unresolved === 1 ? '' : 's'}; ${activeIncidents.length} monitoring incident row${activeIncidents.length === 1 ? '' : 's'} loaded`,
			detail: `All ${rawRows} supplied overview alert rows matched loaded monitoring incidents, but the overview unresolved total (${unresolved}) differs from loaded monitoring incident rows (${activeIncidents.length}).`,
			meta: [
				`Count: ${unresolved}`,
				'source: overview API',
				`Supplied alert rows: ${rawRows}`,
				`Monitoring incidents loaded: ${activeIncidents.length}`
			].join(' · '),
			links: [{ label: 'Open incidents', href: '/alerts?tab=incidents' }],
			count: unresolved,
			grouped: false,
			incidentId: null
		});
	} else if (grouped.size === 0 && unresolved === 0) {
		if (input.incidentsState === 'error' && activeIncidents.length === 0) {
			items.push({
				id: 'alert:incident-error',
				kind: 'incident',
				severity: 'warning',
				title: input.incidentsStale
					? 'Incident details unavailable (stale)'
					: 'Incident details unavailable',
				detail: input.incidentsStale
					? 'Incident details could not be refreshed and no overview alert summary is available (stale).'
					: 'Incident details could not be loaded and no overview alert summary is available.',
				meta: input.incidentsStale
					? 'Source: monitoring incidents API · stale: incident refresh failed; no current incident rows or overview alert summary available'
					: 'Source: monitoring incidents API · incident detail request failed; no incident rows or overview alert summary available',
				links: [{ label: 'Open incidents', href: '/alerts?tab=incidents' }],
				count: 1,
				grouped: false,
				incidentId: null
			});
		} else if (input.incidentsState === 'loading' && activeIncidents.length === 0) {
			items.push({
				id: 'alert:incidents-loading',
				kind: 'incident',
				severity: 'info',
				title: input.incidentsLoaded
					? 'Refreshing incident details…'
					: 'Loading incident details…',
				detail: input.incidentsLoaded
					? 'Refreshing incident details; no current incident details are available.'
					: 'Loading incident details; checking monitoring incidents before declaring the fleet clear.',
				meta: `Source: monitoring incidents API · ${
					input.incidentsLoaded ? 'refreshing incident details' : 'loading incident details'
				}`,
				links: [{ label: 'Open incidents', href: '/alerts?tab=incidents' }],
				count: 1,
				grouped: false,
				incidentId: null
			});
		}
	}
}

function addIncidentItems(
	items: AttentionItem[],
	incidents: Incident[],
	incidentsTotal: number,
	input: BuildAttentionInput
): void {
	const active = incidents.filter((incident) => incident.status !== 'resolved');
	if (active.length === 0) return;
	const grouped = new Map<string, Incident[]>();
	for (const incident of active) {
		const key =
			incident.dedup_key?.trim() ||
			`${incident.rule_id ?? 'rule'}:${incident.target_kind}:${incident.target_id}:${incident.message}`;
		const existing = grouped.get(key);
		if (existing) existing.push(incident);
		else grouped.set(key, [incident]);
	}
	for (const [key, group] of grouped) {
		const first = group[0];
		const severity = group.reduce<AttentionSeverity>(
			(worst, incident) =>
				SEVERITY_ORDER[alertSeverity(incident.severity)] < SEVERITY_ORDER[worst]
					? alertSeverity(incident.severity)
					: worst,
			'info'
		);
		const target = `${first.target_kind}/${first.target_id}`;
		const targetLink = targetHref(first.target_kind, first.target_id);
		const links: AttentionLink[] = [];
		if (targetLink && targetLink !== '#') {
			links.push({
				label: `Open ${resourceLabel(first.target_kind)} ${first.target_id}`,
				href: targetLink
			});
		}
		links.push({ label: 'Open incidents', href: '/alerts?tab=incidents' });
		if (first.target_kind === 'node') {
			links.push({
				label: 'Investigate monitoring',
				href: `/nodes/${encodeURIComponent(first.target_id)}?tab=monitoring`
			});
		} else if (first.target_kind === 'vm') {
			links.push({
				label: 'Investigate monitoring',
				href: `/vms/${encodeURIComponent(first.target_id)}?tab=metrics`
			});
		}
		const metaParts = [
			group.length > 1 ? `${group.length} duplicate signals grouped` : null,
			`Target ${target}`,
			`Status ${first.status}`,
			first.rule_id ? `Rule ${first.rule_id}` : null,
			`Source: monitoring incidents API`,
			incidentsTotal > active.length ? `Showing ${active.length} of ${incidentsTotal} unresolved` : null,
			input.incidentsStale
				? 'Stale: incident refresh failed; showing last successful incident details'
				: null,
			input.incidentsState === 'loading'
				? 'Refreshing incident details; showing retained incident details'
				: null
		].filter(Boolean);
		items.push({
			id: `incident:${key}`,
			kind: 'incident',
			severity,
			title: first.message,
			detail: first.last_observed
				? `Last observed: ${first.last_observed}`
				: 'Last observed measurement was not reported.',
			meta: metaParts.join(' · '),
			links,
			count: group.length,
			grouped: group.length > 1,
			targetKind: first.target_kind,
			targetId: first.target_id,
			incidentId: first.alert_id
		});
	}
}

function addFailedOperationItems(
	items: AttentionItem[],
	overview: OverviewModel,
	input: BuildAttentionInput
): void {
	const seen = new Set<string>();
	const candidates: Array<{ task: OverviewTask; source: string }> = [];
	const failureRows = input.failureTasks ?? [];
	const failureRowsCount = failureRows.length;
	const failureTotal = Math.max(0, input.failureTasksTotal ?? failureRowsCount);
	const limitNote =
		failureTotal > failureRowsCount
			? `Showing ${failureRowsCount} of ${failureTotal} failed/rejected/conflict tasks (bounded)`
			: null;
	const failedStatuses = (input.failureTasksFailedStatuses ?? [])
		.map((status) => status.trim())
		.filter(Boolean);
	const failedStatusList = failedStatuses.length
		? failedStatuses.join(', ')
		: 'failed, rejected, conflict';
	const partialFailure = input.failureTasksPartial === true;
	const failureLookupNote =
		input.failureTasksState === 'error'
			? partialFailure
				? input.failureTasksStale
					? `Partial failure: ${failedStatusList} task query failed; showing fresh rows for other statuses and retained stale rows for ${failedStatusList}`
					: `Partial failure: ${failedStatusList} task query failed; showing rows for other statuses`
				: input.failureTasksStale
					? `Stale: failure-task refresh failed; showing last successful failure tasks${
							failedStatuses.length ? ` · failed statuses: ${failedStatusList}` : ''
						}`
					: `Failure-task lookup unavailable; showing overview recent tasks${
							failedStatuses.length ? ` · failed statuses: ${failedStatusList}` : ''
						}`
			: input.failureTasksState === 'loading'
				? 'Loading failed/rejected/conflict tasks'
				: null;

	for (const row of failureRows) {
		const status = normalizeTaskStatus(row.status);
		if (status !== 'failed' && status !== 'rejected' && status !== 'conflict') continue;
		if (row.task_id && seen.has(row.task_id)) continue;
		if (row.task_id) seen.add(row.task_id);
		const operation = row.operation || row.resource_name || row.resource_id || 'Operation';
		candidates.push({
			task: {
				task_id: row.task_id,
				status: row.status,
				summary: operation,
				resource_kind: row.resource_kind,
				resource_id: row.resource_id ?? '',
				operation,
				started_unix_ms: row.started_unix_ms ?? 0,
				error_code: row.error_code ?? null,
				error_message: row.error_message ?? null
			},
			source: 'tasks API (failed, rejected, conflict)'
		});
	}
	for (const task of overview.recent_tasks) {
		const status = normalizeTaskStatus(task.status);
		if (status !== 'failed' && status !== 'rejected' && status !== 'conflict') continue;
		if (task.task_id && seen.has(task.task_id)) continue;
		if (task.task_id) seen.add(task.task_id);
		candidates.push({ task, source: 'overview recent tasks' });
	}

	let addedFailureItems = 0;
	for (const { task, source } of candidates) {
		const status = normalizeTaskStatus(task.status);
		const meta = getTaskStatusMeta(task.status);
		const cause = getTaskFailureCause(task);
		const code = sanitizeDiagnosticText(cause?.code ?? null);
		const message = sanitizeDiagnosticText(cause?.message ?? null);
		const operation = task.operation || task.summary || 'Operation';
		const links: AttentionLink[] = [];
		const targetLink = resourceHref(task.resource_kind, task.resource_id);
		if (targetLink) {
			links.push({
				label: `Open ${resourceLabel(task.resource_kind)} ${task.resource_id}`,
				href: targetLink
			});
		}
		if (task.task_id) {
			links.push({ label: 'View task detail', href: taskDetailHref(task.task_id) });
		}
		links.push({ label: 'Review failed tasks', href: failedTaskFilterHref(task.status) });
		const detailParts = [
			task.resource_id ? `${task.resource_kind}/${task.resource_id}` : null,
			message,
			!message && code ? `Failure code ${code}` : null,
			!message && !code ? 'No failure cause recorded.' : null
		].filter(Boolean);
		const metaParts = [
			code ? `Cause ${code}` : null,
			task.task_id ? `Task ${task.task_id}` : null,
			`Status ${meta.label}`,
			`Source: ${source}`,
			limitNote,
			failureLookupNote
		].filter(Boolean);
		items.push({
			id: `task:${task.task_id || `${operation}:${task.resource_kind}:${task.resource_id}`}`,
			kind: 'failed-operation',
			severity: status === 'rejected' ? 'warning' : 'critical',
			title: `${operation} ${meta.label.toLowerCase()}`,
			detail: detailParts.join(' · '),
			meta: metaParts.join(' · '),
			links,
			count: 1,
			grouped: false,
			targetKind: task.resource_kind,
			targetId: task.resource_id,
			taskId: task.task_id || null
		});
		addedFailureItems += 1;
	}
	if (addedFailureItems > 0) return;
	if (input.failureTasksState === 'error') {
		items.push({
			id: 'task:failure-lookup',
			kind: 'failed-operation',
			severity: 'warning',
			title: partialFailure
				? 'Failed/rejected/conflict task lookup partially unavailable'
				: input.failureTasksStale
					? 'Failed/rejected/conflict task refresh failed'
					: 'Failed/rejected/conflict task lookup unavailable',
			detail: partialFailure
				? `Some task status queries failed (${failedStatusList}); other status rows were checked${
						input.failureTasksStale
							? ' and previously loaded rows were retained as stale'
							: ''
					}.`
				: input.failureTasksStale
					? 'Showing the last successful task acquisition; newer failed, rejected, or conflict tasks may be missing.'
					: 'Could not load failed, rejected, or conflict tasks; failed operations may be missing.',
			meta: [failureLookupNote, 'Source: tasks API (failed, rejected, conflict)']
				.filter(Boolean)
				.join(' · '),
			links: [
				{ label: 'Review failed tasks', href: '/tasks?status=failed' },
				{ label: 'Review tasks', href: '/tasks' }
			],
			count: 1,
			grouped: false
		});
	} else if (input.failureTasksState === 'loading') {
		items.push({
			id: 'task:failure-lookup-loading',
			kind: 'failed-operation',
			severity: 'info',
			title: 'Loading failed/rejected/conflict tasks…',
			detail: 'Checking separate task queries before declaring failed operations clear.',
			meta: 'Source: tasks API (failed, rejected, conflict) · Loading failed/rejected/conflict tasks',
			links: [{ label: 'Review tasks', href: '/tasks' }],
			count: 1,
			grouped: false
		});
	}
}

function addFreshnessItems(
	items: AttentionItem[],
	input: BuildAttentionInput
): void {
	if (input.authExpired) {
		items.push({
			id: 'freshness:auth',
			kind: 'freshness',
			severity: 'critical',
			title: 'Session expired — live updates unavailable',
			detail: 'Sign in again to resume fleet refreshes and live task updates.',
			meta: 'Source: live update status',
			links: [
				{ label: 'Sign in again', href: '/login' },
				{ label: 'Review incidents', href: '/alerts?tab=incidents' }
			],
			count: 1,
			grouped: false
		});
		return;
	}
	if (input.acquisitionStale) {
		items.push({
			id: 'freshness:stale',
			kind: 'freshness',
			severity: 'warning',
			title: 'Data may be stale — refresh unavailable',
			detail: 'Showing last known fleet overview. Host observations may be outdated; review state before acting.',
			meta: 'Source: last successful overview fetch · live update status',
			links: [
				{ label: 'Review hosts', href: '/nodes' },
				{ label: 'Review instances', href: '/vms' }
			],
			count: 1,
			grouped: false
		});
	}
	if (input.liveDegraded) {
		items.push({
			id: 'freshness:live',
			kind: 'freshness',
			severity: 'warning',
			title: 'Live updates degraded',
			detail:
				input.liveLabel ??
				'Live task updates are unavailable; falling back to polling. Task changes may be delayed.',
			meta: 'Source: live task update status',
			links: [
				{ label: 'Review tasks', href: '/tasks' },
				{ label: 'Review failed tasks', href: '/tasks?status=failed' }
			],
			count: 1,
			grouped: false
		});
	}
}

function addCapacityItems(
	items: AttentionItem[],
	capacity: CapacityOverview
): void {
	for (const hotspot of capacity.hotspots) {
		const targetLink = resourceHref('node', hotspot.nodeId);
		const links: AttentionLink[] = [];
		if (targetLink) {
			links.push({ label: `Open host ${hotspot.nodeId}`, href: targetLink });
			links.push({
				label: 'Inspect host monitoring',
				href: `/nodes/${encodeURIComponent(hotspot.nodeId)}?tab=monitoring`
			});
		}
		const ageLabel =
			hotspot.sampleAgeSeconds === null
				? 'Sample age: not reported'
				: `Sample age: ${formatAgeSeconds(hotspot.sampleAgeSeconds)}`;
		items.push({
			id: hotspot.id,
			kind: 'capacity',
			severity: hotspot.level === 'critical' ? 'critical' : 'warning',
			title: `${hotspot.nodeName} ${hotspot.label.toLowerCase()} at ${formatPercent(hotspot.ratio)}`,
			detail: hotspot.detail,
			meta: `${ageLabel} · Source: node placement projection`,
			links,
			count: 1,
			grouped: false,
			targetKind: 'node',
			targetId: hotspot.nodeId
		});
	}
}

/**
 * Build the default-overview attention list in priority order: failed
 * operations and unresolved incidents, degraded freshness/live updates, then
 * capacity allocation pressure. Duplicate incident signals are grouped by
 * their dedup key; independent incidents stay separate.
 */
export function buildAttentionItems(input: BuildAttentionInput): AttentionItem[] {
	const items: AttentionItem[] = [];
	addFailedOperationItems(items, input.overview, input);
	const activeIncidents = (input.incidents ?? []).filter(
		(incident) => incident.status !== 'resolved'
	);
	if (activeIncidents.length > 0) {
		addIncidentItems(
			items,
			activeIncidents,
			input.incidentsTotal ?? activeIncidents.length,
			input
		);
	}
	// Overview alert rows and monitoring incidents are different sources:
	// merge them, skipping only overview rows already represented by a
	// loaded monitoring incident (matching alert id or content/severity).
	addAlertItems(items, input.overview, input, activeIncidents);
	addFreshnessItems(items, input);
	addCapacityItems(
		items,
		input.capacity ?? buildCapacityOverview(input.nodes, input.nowMs ?? Date.now())
	);
	return items
		.map((item, index) => ({ item, index }))
		.sort((a, b) => {
			const kind = KIND_ORDER[a.item.kind] - KIND_ORDER[b.item.kind];
			if (kind !== 0) return kind;
			const severity = SEVERITY_ORDER[a.item.severity] - SEVERITY_ORDER[b.item.severity];
			if (severity !== 0) return severity;
			return a.index - b.index;
		})
		.map(({ item }) => item);
}

/**
 * Critical indicators stay visible even if customization hides or collapses
 * the customizable attention panel. Capacity warnings are not pinned unless
 * they cross the critical pressure threshold.
 */
export function selectCriticalPinItems(
	items: AttentionItem[],
	attentionVisible: boolean,
	attentionCollapsed: boolean
): AttentionItem[] {
	if (attentionVisible && !attentionCollapsed) return [];
	return items.filter((item) => item.kind !== 'capacity' || item.severity === 'critical');
}
