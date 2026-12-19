import { ACTION_LABELS } from '#lib/shell/operator-vocabulary.ts';
import type { OperationContext } from './operation-outcome.ts';

const NODE_ACTION_LABELS: Record<string, string> = {
	drain: ACTION_LABELS.drainHost,
	enter_maintenance: ACTION_LABELS.enterMaintenance,
	exit_maintenance: ACTION_LABELS.exitMaintenance,
	pause_scheduling: ACTION_LABELS.pauseScheduling,
	resume_scheduling: ACTION_LABELS.resumeScheduling,
	remove: ACTION_LABELS.removeHost
};

export function nodeActionLabel(action: string): string {
	const normalized = action.trim().toLowerCase();
	return NODE_ACTION_LABELS[normalized] ?? normalized.replace(/_/g, ' ');
}

export function nodeOperationContext(
	action: string,
	target: { id?: string; name?: string }
): Partial<OperationContext> {
	return {
		action,
		actionLabel: nodeActionLabel(action),
		targetKind: 'node',
		targetId: target.id,
		targetLabel: target.name ?? target.id
	};
}
