import type {
	InstanceActionContext,
	InstanceActionDefinition,
	InstanceActionId,
	InstanceStatus
} from '#lib/api/types.ts';

const NOT_OBSERVED = 'Power state not observed';
const STOPPED_REASON = 'Instance is stopped';

/** Lifecycle mutations that are refused to viewers by the BFF. */
const MUTATING_ACTIONS: ReadonlySet<InstanceActionId> = new Set([
	'start',
	'pause',
	'resume',
	'restart',
	'shutdown',
	'poweroff',
	'migrate',
	'nmi',
	'delete'
]);

/** Mutations whose BFF route requires the admin role (not merely operator). */
const ADMIN_ONLY_ACTIONS: ReadonlySet<InstanceActionId> = new Set(['nmi']);

const PENDING_ALIASES: Record<string, InstanceActionId> = {
	stop: 'shutdown',
	reboot: 'restart'
};

const ALL_ACTIONS: readonly InstanceActionId[] = [
	'open',
	'console',
	'start',
	'pause',
	'resume',
	'restart',
	'shutdown',
	'poweroff',
	'migrate',
	'nmi',
	'delete'
];

/**
 * Normalize the backend/observed power vocabulary (including the BFF's
 * `Failed` spelling) into the presentation status union. Anything unknown is
 * treated conservatively as `unknown` so observation-dependent actions stay
 * disabled.
 */
export function normalizeInstanceStatus(status: unknown): InstanceStatus {
	const value = typeof status === 'string' ? status.trim().toLowerCase() : '';
	if (value === 'running') return 'running';
	if (value === 'stopped') return 'stopped';
	if (value === 'paused') return 'paused';
	if (value === 'failed' || value === 'error') return 'error';
	return 'unknown';
}

type RoleClass = 'allowed' | 'viewer' | 'unknown';

function classifyRole(role: string | null | undefined): RoleClass {
	const value = typeof role === 'string' ? role.trim().toLowerCase() : '';
	if (value === 'admin' || value === 'operator') return 'allowed';
	if (value === 'viewer') return 'viewer';
	return 'unknown';
}

function permissionReason(
	role: RoleClass,
	capabilities: InstanceActionContext['capabilities'],
	roleResolved: boolean
): string | undefined {
	if (!roleResolved) return 'Checking permissions...';
	if (role === 'viewer') return 'Requires operator or admin role';
	if (role === 'unknown') return 'Role not confirmed; sign in again';
	if (capabilities?.manage === false) return 'Lifecycle actions are unavailable for this session';
	return undefined;
}

function adminPermissionReason(
	role: RoleClass,
	rawRole: string | null | undefined,
	capabilities: InstanceActionContext['capabilities'],
	roleResolved: boolean
): string | undefined {
	if (!roleResolved) return 'Checking permissions...';
	if (role === 'unknown') return 'Role not confirmed; sign in again';
	if (typeof rawRole !== 'string' || rawRole.trim().toLowerCase() !== 'admin') {
		return 'Requires admin role';
	}
	if (capabilities?.manage === false) return 'Lifecycle actions are unavailable for this session';
	return undefined;
}

function initialStateActions(status: InstanceStatus): InstanceActionDefinition[] {
	const isRunning = status === 'running';
	const isStopped = status === 'stopped';
	const isError = status === 'error';
	const isPaused = status === 'paused';
	// #799: an unobserved VM keeps Start and Delete available (they set
	// desired state / remove the record) while observation-dependent actions
	// stay disabled.
	const isUnknown = status === 'unknown';
	const stoppedLike = isStopped || isError;
	const observedActive = isRunning || isPaused;

	// Rename is not part of the supported action set; it was removed in A6
	// rather than exposing a dead placeholder until a backend mutation exists.
	const defs: Record<
		InstanceActionId,
		Omit<InstanceActionDefinition, 'enabled' | 'disabledReason'> & {
			enabled: boolean;
			disabledReason?: string;
		}
	> = {
		open: {
			id: 'open',
			label: 'Open',
			enabled: true,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar'
		},
		console: {
			id: 'console',
			label: 'Console',
			enabled: observedActive,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar',
			disabledReason: isUnknown ? NOT_OBSERVED : stoppedLike ? STOPPED_REASON : undefined
		},
		start: {
			id: 'start',
			label: 'Start',
			enabled: isStopped || isError || isPaused || isUnknown,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar',
			active: isRunning,
			disabledReason: isRunning ? 'Already running' : undefined
		},
		pause: {
			id: 'pause',
			label: 'Pause',
			enabled: isRunning,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar',
			disabledReason: isUnknown ? NOT_OBSERVED : stoppedLike ? STOPPED_REASON : undefined
		},
		resume: {
			id: 'resume',
			label: 'Resume',
			enabled: isPaused,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar',
			disabledReason: isUnknown ? NOT_OBSERVED : stoppedLike ? STOPPED_REASON : undefined
		},
		restart: {
			id: 'restart',
			label: 'Restart',
			enabled: observedActive,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar',
			disabledReason: isUnknown ? NOT_OBSERVED : stoppedLike ? STOPPED_REASON : undefined
		},
		shutdown: {
			id: 'shutdown',
			label: 'Shutdown',
			enabled: observedActive,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'toolbar',
			disabledReason: isUnknown ? NOT_OBSERVED : stoppedLike ? STOPPED_REASON : undefined
		},
		poweroff: {
			id: 'poweroff',
			label: 'Power Off',
			enabled: observedActive || isError,
			dangerous: true,
			requiresConfirmation: true,
			placement: 'menu',
			disabledReason: isUnknown ? NOT_OBSERVED : isStopped ? STOPPED_REASON : undefined
		},
		migrate: {
			id: 'migrate',
			label: 'Migrate',
			enabled: observedActive,
			dangerous: false,
			requiresConfirmation: false,
			placement: 'menu',
			disabledReason: isUnknown ? NOT_OBSERVED : stoppedLike ? STOPPED_REASON : undefined
		},
		nmi: {
			id: 'nmi',
			label: 'Inject NMI',
			enabled: isRunning,
			dangerous: true,
			requiresConfirmation: true,
			placement: 'menu',
			disabledReason: isRunning ? undefined : isUnknown ? NOT_OBSERVED : 'Instance is not running'
		},
		delete: {
			id: 'delete',
			label: 'Delete',
			enabled: true,
			dangerous: true,
			requiresConfirmation: true,
			placement: 'menu'
		}
	};

	return ALL_ACTIONS.filter((id) => {
		// The toolbar exposes one state-aware Pause/Resume toggle.
		if (id === 'pause') return !isPaused;
		if (id === 'resume') return isPaused;
		return true;
	}).map((id) => {
		const action = defs[id];
		return {
			...action,
			disabledReason: action.enabled ? undefined : action.disabledReason
		};
	});
}

/**
 * Shared instance action availability model for the sidebar and VM detail.
 *
 * Role and capability hints are UX-only: the BFF remains authoritative. An
 * explicit viewer role or missing/unknown role disables lifecycle mutations
 * (conservative), and a false capability disables its action; stale `true`
 * capabilities never override an unobserved power state. While an action is
 * pending every action is disabled so an in-flight mutation cannot be
 * submitted twice.
 */
export function resolveInstanceActions(context: InstanceActionContext = {}): InstanceActionDefinition[] {
	const status = normalizeInstanceStatus(context.status);
	const role = classifyRole(context.role);
	const capabilities = context.capabilities;
	const actions = initialStateActions(status);

	const roleResolved = context.roleResolved !== false;
	const roleReason = permissionReason(role, capabilities, roleResolved);
	const adminReason = adminPermissionReason(role, context.role, capabilities, roleResolved);
	for (const action of actions) {
		if (MUTATING_ACTIONS.has(action.id)) {
			const reason = ADMIN_ONLY_ACTIONS.has(action.id) ? adminReason : roleReason;
			if (reason) {
				action.enabled = false;
				action.disabledReason = reason;
			}
		}
		if (action.id === 'migrate' && capabilities?.migrate === false) {
			action.enabled = false;
			action.disabledReason = 'Migration is unavailable for this instance';
		}
		if (action.id === 'console' && capabilities?.console === false) {
			action.enabled = false;
			action.disabledReason = 'Console is unavailable for this instance';
		}
	}

	const rawPending = typeof context.pendingAction === 'string' ? context.pendingAction.trim() : '';
	if (rawPending) {
		const pendingId = (PENDING_ALIASES[rawPending] ?? rawPending) as InstanceActionId;
		const pendingAction = actions.find((action) => action.id === pendingId);
		const pendingLabel = pendingAction?.label.toLowerCase();
		for (const action of actions) {
			action.enabled = false;
			if (pendingAction && action.id === pendingId) {
				action.pending = true;
				action.disabledReason = `${pendingAction.label} in progress`;
			} else if (pendingLabel) {
				action.disabledReason = `Wait for ${pendingLabel} to finish`;
			} else {
				action.disabledReason = 'Another action is in progress';
			}
		}
	}

	return actions;
}

/**
 * Backwards-compatible helper for callers that only pass a status string.
 * The context form accepts role/capabilities/pending so both the sidebar and
 * VM detail resolve availability from the same rules.
 */
export function buildInstanceActions(
	statusOrContext: InstanceStatus | string | InstanceActionContext,
	context: Omit<InstanceActionContext, 'status'> = {}
): InstanceActionDefinition[] {
	if (typeof statusOrContext === 'string') {
		const role = 'role' in context ? context.role : 'operator';
		return resolveInstanceActions({ ...context, status: statusOrContext, role });
	}
	return resolveInstanceActions(statusOrContext);
}
