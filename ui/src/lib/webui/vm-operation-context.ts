import type { OperationContext } from './operation-outcome.ts';

const ACTION_META: Record<
	string,
	{ action: string; actionLabel: string; pendingNote?: string }
> = {
	delete: {
		action: 'DeleteVm',
		actionLabel: 'Delete VM',
		pendingNote: 'The instance remains until the deletion operation completes.'
	},
	start: {
		action: 'StartVm',
		actionLabel: 'Start VM',
		pendingNote: 'The guest is not running until the operation completes.'
	},
	stop: {
		action: 'StopVm',
		actionLabel: 'Shutdown VM',
		pendingNote: 'The guest is not stopped until the operation completes.'
	},
	shutdown: {
		action: 'StopVm',
		actionLabel: 'Shutdown VM',
		pendingNote: 'The guest is not stopped until the operation completes.'
	},
	poweroff: {
		action: 'ForceStopVm',
		actionLabel: 'Power off VM',
		pendingNote: 'The guest is not stopped until the operation completes.'
	},
	forceoff: {
		action: 'ForceStopVm',
		actionLabel: 'Power off VM',
		pendingNote: 'The guest is not stopped until the operation completes.'
	},
	restart: {
		action: 'RebootVm',
		actionLabel: 'Restart VM',
		pendingNote: 'The guest is not restarted until the operation completes.'
	},
	reboot: {
		action: 'RebootVm',
		actionLabel: 'Restart VM',
		pendingNote: 'The guest is not restarted until the operation completes.'
	},
	migrate: {
		action: 'MigrateVm',
		actionLabel: 'Migrate VM',
		pendingNote: 'The migration target is not confirmed until the operation completes.'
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
		actionLabel: 'Create VM',
		targetKind: 'vm',
		targetLabel: name.trim(),
		pendingNote: 'The guest is not running until the operation completes.',
		expectOperationReference: true
	};
}
