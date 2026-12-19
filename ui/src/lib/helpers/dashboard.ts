import type { NodeWithResources, VM } from '#lib/api/types.ts';
import type { OverviewResponse } from '#lib/bff/types.ts';
import type { ShellTone } from '#lib/shell/app-shell.ts';
import { getTaskStatusMeta } from '#lib/webui/tasks.ts';
import { describeNodeObservation } from '#lib/webui/freshness.ts';

// ------------------------------------------------------------------
// Overview model types
// ------------------------------------------------------------------

export type OverviewAlert = {
	summary: string;
	scope: string;
	severity: 'critical' | 'warning' | 'info';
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
			summary: alert.summary,
			scope: alert.scope,
			severity: alert.severity as OverviewAlert['severity']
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

export type PanelId = 'briefing' | 'attention' | 'pipeline';

export const dashboardPanelStorageKey = 'chv.fleet-overview.panels.v1';

export const defaultPanelState: Record<PanelId, boolean> = {
	briefing: true,
	attention: true,
	pipeline: true
};

export const dashboardPanels: { id: PanelId; label: string }[] = [
	{ id: 'briefing', label: 'Summary' },
	{ id: 'attention', label: 'Needs attention' },
	{ id: 'pipeline', label: 'Active tasks' }
];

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
		.filter((task) =>
			['queued', 'running', 'pending', 'accepted', 'in_progress'].includes(task.status.toLowerCase())
		)
		.map((task) => task.resource_id)
		.filter(Boolean);
}

export interface FleetBriefingItem {
	label: string;
	value: string;
	note: string;
}

export function buildFleetBriefing(
	overview: OverviewModel,
	nodes: NodeWithResources[],
	vms: VM[],
	nowMs: number = Date.now(),
	acquisitionStale = false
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

	return [
		{
			label: 'Host reporting',
			value: `${nodes.length} hosts`,
			note: hostNote
		},
		{
			label: 'Instance state',
			value: `Observed: ${overview.vms_observed_running} running of ${overview.vms_total || vms.length}`,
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
