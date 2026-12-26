import { ACTION_LABELS } from '#lib/shell/operator-vocabulary.ts';
import type { OperationContext } from './operation-outcome.ts';

const ACTION_META: Record<
	string,
	{ action: string; actionLabel: string; pendingNote?: string }
> = {
	delete: {
		action: 'DeleteVm',
		actionLabel: ACTION_LABELS.deleteInstance,
		pendingNote: 'The instance remains until the deletion task completes.'
	},
	start: {
		action: 'StartVm',
		actionLabel: ACTION_LABELS.startInstance,
		pendingNote: 'The guest is not running until the task completes.'
	},
	pause: {
		action: 'PauseVm',
		actionLabel: ACTION_LABELS.pauseInstance,
		pendingNote: 'The guest is not paused until the task completes.'
	},
	resume: {
		action: 'ResumeVm',
		actionLabel: ACTION_LABELS.resumeInstance,
		pendingNote: 'The guest is not running until the task completes.'
	},
	stop: {
		action: 'StopVm',
		actionLabel: ACTION_LABELS.shutdownInstance,
		pendingNote: 'The guest is not stopped until the task completes.'
	},
	shutdown: {
		action: 'StopVm',
		actionLabel: ACTION_LABELS.shutdownInstance,
		pendingNote: 'The guest is not stopped until the task completes.'
	},
	poweroff: {
		action: 'ForceStopVm',
		actionLabel: ACTION_LABELS.powerOffInstance,
		pendingNote: 'The guest is not stopped until the task completes.'
	},
	forceoff: {
		action: 'ForceStopVm',
		actionLabel: ACTION_LABELS.powerOffInstance,
		pendingNote: 'The guest is not stopped until the task completes.'
	},
	restart: {
		action: 'RebootVm',
		actionLabel: ACTION_LABELS.restartInstance,
		pendingNote: 'The guest is not restarted until the task completes.'
	},
	reboot: {
		action: 'RebootVm',
		actionLabel: ACTION_LABELS.restartInstance,
		pendingNote: 'The guest is not restarted until the task completes.'
	},
	migrate: {
		action: 'MigrateVm',
		actionLabel: ACTION_LABELS.migrateInstance,
		pendingNote: 'The migration target is not confirmed until the task completes.'
	},
	nmi: {
		action: 'InjectNmiVm',
		actionLabel: ACTION_LABELS.injectNmi,
		pendingNote: 'NMI injection is a diagnostic side effect and may crash the guest OS.'
	},
	metadata: {
		action: 'UpdateVmMetadata',
		actionLabel: ACTION_LABELS.updateInstanceMetadata,
		pendingNote: 'Metadata changes are applied without restarting or touching the instance.'
	}
};

export function vmOperationContext(
	action: string,
	target: { id?: string; name?: string }
): Partial<OperationContext> {
	const meta = ACTION_META[action.toLowerCase()] ?? {
		action: action,
		actionLabel: action
	};
	return {
		...meta,
		targetKind: 'vm',
		targetId: target.id,
		targetLabel: target.name ?? target.id,
		expectOperationReference: true
	};
}

export function createVmOperationContext(name: string): Partial<OperationContext> {
	return {
		action: 'CreateVm',
		actionLabel: ACTION_LABELS.createInstance,
		targetKind: 'vm',
		targetLabel: name.trim(),
		pendingNote: 'The guest is not running until the task completes.',
		expectOperationReference: true
	};
}
