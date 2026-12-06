import type {
	InstanceActionDefinition,
	InstanceStatus
} from '#lib/api/types.ts';

/**
 * Build the complete list of instance actions with availability
 * determined by the instance's current power state.
 *
 * @param status - current instance status
 * @returns ordered list of action definitions
 */
export function buildInstanceActions(status: InstanceStatus): InstanceActionDefinition[] {
	const s = status.toLowerCase() as InstanceStatus;

	const isRunning = s === 'running';
	const isStopped = s === 'stopped';
	const isError = s === 'error';
	const isPaused = s === 'paused';
	// #799: core-managed VMs report `actual_state='unknown'` because the
	// agent has no independent observation — the state is the CP desired
	// projection. `Start` must stay available (it sets the desired state);
	// guest-console/shutdown/restart require an actual observation.
	const isUnknown = s === 'unknown';
	const notObserved = 'Power state not observed';

	return [
		{
			id: 'open',
			label: 'Open',
			enabled: true,
			dangerous: false,
			requiresConfirmation: false
		},
		{
			id: 'console',
			label: 'Console',
			enabled: isRunning || isPaused,
			dangerous: false,
			requiresConfirmation: false,
			disabledReason: isUnknown ? notObserved : isStopped || isError ? 'Instance is stopped' : undefined
		},
		{
			id: 'start',
			label: 'Start',
			enabled: isStopped || isError || isPaused || isUnknown,
			dangerous: false,
			requiresConfirmation: false,
			disabledReason: isRunning ? 'Already running' : undefined
		},
		{
			id: 'shutdown',
			label: 'Shutdown',
			enabled: isRunning || isPaused,
			dangerous: false,
			requiresConfirmation: false,
			disabledReason: isUnknown ? notObserved : isStopped || isError ? 'Instance is stopped' : undefined
		},
		{
			id: 'poweroff',
			label: 'Power Off',
			enabled: isRunning || isPaused || isError,
			dangerous: true,
			requiresConfirmation: true,
			disabledReason: isUnknown ? notObserved : isStopped ? 'Instance is stopped' : undefined
		},
		{
			id: 'restart',
			label: 'Restart',
			enabled: isRunning || isPaused,
			dangerous: false,
			requiresConfirmation: false,
			disabledReason: isUnknown ? notObserved : isStopped || isError ? 'Instance is stopped' : undefined
		},
		{
			id: 'rename',
			label: 'Rename',
			enabled: false,
			dangerous: false,
			requiresConfirmation: false,
			disabledReason: 'Not yet supported'
		},
		{
			id: 'delete',
			label: 'Delete',
			enabled: true,
			dangerous: true,
			requiresConfirmation: true
		}
	];
}
