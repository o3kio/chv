import type { ShellTone } from '#lib/shell/app-shell.ts';

export type TaskStatusKey =
	| 'queued'
	| 'pending'
	| 'accepted'
	| 'running'
	| 'retry-pending'
	| 'succeeded'
	| 'failed'
	| 'rejected'
	| 'cancelled'
	| 'superseded'
	| 'conflict'
	| 'awaiting-operator-input'
	| 'unknown';

export interface TaskStatusMeta {
	key: TaskStatusKey;
	label: string;
	detail: string;
	tone: ShellTone;
}

const TASK_STATUS_META: Record<TaskStatusKey, TaskStatusMeta> = {
	queued: {
		key: 'queued',
		label: 'Queued',
		detail: 'Queued for execution',
		tone: 'warning'
	},
	pending: {
		key: 'pending',
		label: 'Pending',
		detail: 'Waiting for a worker',
		tone: 'warning'
	},
	accepted: {
		key: 'accepted',
		label: 'Accepted',
		detail: 'Accepted for execution',
		tone: 'warning'
	},
	running: {
		key: 'running',
		label: 'In progress',
		detail: 'Actively applying changes',
		tone: 'degraded'
	},
	'retry-pending': {
		key: 'retry-pending',
		label: 'Retry pending',
		detail: 'Waiting for a scheduled retry',
		tone: 'warning'
	},
	succeeded: {
		key: 'succeeded',
		label: 'Completed',
		detail: 'Finished successfully',
		tone: 'healthy'
	},
	failed: {
		key: 'failed',
		label: 'Failed',
		detail: 'Needs operator attention',
		tone: 'failed'
	},
	rejected: {
		key: 'rejected',
		label: 'Rejected',
		detail: 'The request was refused',
		tone: 'failed'
	},
	cancelled: {
		key: 'cancelled',
		label: 'Cancelled',
		detail: 'Stopped before completion',
		tone: 'unknown'
	},
	superseded: {
		key: 'superseded',
		label: 'Superseded',
		detail: 'A newer operation replaced this one',
		tone: 'warning'
	},
	conflict: {
		key: 'conflict',
		label: 'Conflict',
		detail: 'The operation conflicted with current state',
		tone: 'failed'
	},
	'awaiting-operator-input': {
		key: 'awaiting-operator-input',
		label: 'Awaiting Input',
		detail: 'Paused for operator decision',
		tone: 'warning'
	},
	unknown: {
		key: 'unknown',
		label: 'Unknown',
		detail: 'Status could not be determined',
		tone: 'unknown'
	}
};

export function normalizeTaskStatus(state: string | undefined): TaskStatusKey {
	const normalized = state?.trim().toLowerCase();

	switch (normalized) {
		case 'queued':
			return 'queued';
		case 'pending':
			return 'pending';
		case 'accepted':
			return 'accepted';
		case 'running':
		case 'in_progress':
		case 'in-progress':
			return 'running';
		case 'retrypending':
		case 'retry_pending':
		case 'retry-pending':
			return 'retry-pending';
		case 'succeeded':
		case 'success':
		case 'completed':
			return 'succeeded';
		case 'failed':
		case 'error':
			return 'failed';
		case 'rejected':
			return 'rejected';
		case 'conflict':
			return 'conflict';
		case 'cancelled':
		case 'canceled':
			return 'cancelled';
		case 'stale':
		case 'superseded':
			return 'superseded';
		case 'awaitingoperatorinput':
		case 'awaiting-operator-input':
			return 'awaiting-operator-input';
		default:
			return 'unknown';
	}
}

export function getTaskStatusMeta(state: string | undefined): TaskStatusMeta {
	return TASK_STATUS_META[normalizeTaskStatus(state)];
}

/** Canonical deep-linkable task detail route (#1126). */
export function taskDetailHref(taskId: string): string {
	return `/tasks/${encodeURIComponent(taskId)}`;
}
