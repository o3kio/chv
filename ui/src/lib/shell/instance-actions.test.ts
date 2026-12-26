import { describe, expect, it } from 'vitest';
import {
	buildInstanceActions,
	normalizeInstanceStatus,
	resolveInstanceActions
} from '#lib/shell/instance-actions.ts';

function byId(actions: ReturnType<typeof buildInstanceActions>) {
	return new Map(actions.map((action) => [action.id, action]));
}

function hasActionId(actions: ReturnType<typeof buildInstanceActions>, id: string) {
	return actions.some((action) => String(action.id) === id);
}

describe('normalizeInstanceStatus', () => {
	it('maps failed/error aliases and unknown values conservatively', () => {
		expect(normalizeInstanceStatus('Failed')).toBe('error');
		expect(normalizeInstanceStatus('error')).toBe('error');
		expect(normalizeInstanceStatus('Paused')).toBe('paused');
		expect(normalizeInstanceStatus('running')).toBe('running');
		expect(normalizeInstanceStatus('')).toBe('unknown');
		expect(normalizeInstanceStatus('mystery')).toBe('unknown');
		expect(normalizeInstanceStatus(null)).toBe('unknown');
	});
});

describe('buildInstanceActions', () => {
	it('returns correct actions for a RUNNING instance', () => {
		const actions = buildInstanceActions('running');
		const map = byId(actions);

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(true);
		expect(map.get('start')?.enabled).toBe(false);
		expect(map.get('start')?.disabledReason).toBe('Already running');
		expect(map.get('start')?.active).toBe(true);
		expect(map.get('pause')?.enabled).toBe(true);
		expect(map.get('pause')?.label).toBe('Pause');
		expect(map.get('resume')).toBeUndefined();
		expect(map.get('restart')?.enabled).toBe(true);
		expect(map.get('shutdown')?.enabled).toBe(true);
		expect(map.get('migrate')?.enabled).toBe(true);
		expect(map.get('nmi')?.enabled).toBe(false);
		expect(map.get('nmi')?.disabledReason).toBe('Requires admin role');
		expect(map.get('nmi')?.dangerous).toBe(true);
		expect(map.get('nmi')?.requiresConfirmation).toBe(true);
		expect(map.get('poweroff')?.enabled).toBe(true);
		expect(map.get('poweroff')?.dangerous).toBe(true);
		expect(map.get('poweroff')?.requiresConfirmation).toBe(true);
		expect(hasActionId(actions, 'rename')).toBe(false);
		expect(map.get('delete')?.enabled).toBe(true);
		expect(map.get('delete')?.dangerous).toBe(true);
		expect(map.get('delete')?.requiresConfirmation).toBe(true);
	});

	it('returns correct actions for a STOPPED instance', () => {
		const actions = buildInstanceActions('stopped');
		const map = byId(actions);

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(false);
		expect(map.get('console')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('start')?.active).toBe(false);
		expect(map.get('pause')?.enabled).toBe(false);
		expect(map.get('pause')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('resume')).toBeUndefined();
		expect(map.get('shutdown')?.enabled).toBe(false);
		expect(map.get('shutdown')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('restart')?.enabled).toBe(false);
		expect(map.get('restart')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('migrate')?.enabled).toBe(false);
		expect(map.get('migrate')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('poweroff')?.enabled).toBe(false);
		expect(map.get('poweroff')?.disabledReason).toBe('Instance is stopped');
		expect(hasActionId(actions, 'rename')).toBe(false);
		expect(map.get('delete')?.enabled).toBe(true);
	});

	it('returns correct actions for an ERROR/FAILED instance', () => {
		for (const status of ['error', 'failed'] as const) {
			const actions = resolveInstanceActions({ status, role: 'operator' });
			const map = byId(actions);

			expect(map.get('open')?.enabled).toBe(true);
			expect(map.get('console')?.enabled).toBe(false);
			expect(map.get('start')?.enabled).toBe(true);
			expect(map.get('pause')?.enabled).toBe(false);
			expect(map.get('pause')?.disabledReason).toBe('Instance is stopped');
			expect(map.get('shutdown')?.enabled).toBe(false);
			expect(map.get('restart')?.enabled).toBe(false);
			expect(map.get('migrate')?.enabled).toBe(false);
			expect(map.get('poweroff')?.enabled).toBe(true);
			expect(map.get('poweroff')?.dangerous).toBe(true);
			expect(map.get('delete')?.enabled).toBe(true);
		}
	});

	it('returns correct actions for a PAUSED instance', () => {
		const map = byId(buildInstanceActions('paused'));

		expect(map.get('console')?.enabled).toBe(true);
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('start')?.active).toBe(false);
		expect(map.get('pause')).toBeUndefined();
		expect(map.get('resume')?.enabled).toBe(true);
		expect(map.get('resume')?.label).toBe('Resume');
		expect(map.get('shutdown')?.enabled).toBe(true);
		expect(map.get('restart')?.enabled).toBe(true);
		expect(map.get('migrate')?.enabled).toBe(true);
		expect(map.get('poweroff')?.enabled).toBe(true);
	});

	it('keeps Start and Delete available for an UNKNOWN (unobserved) instance', () => {
		const map = byId(buildInstanceActions('unknown'));

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(false);
		expect(map.get('console')?.disabledReason).toBe('Power state not observed');
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('pause')?.enabled).toBe(false);
		expect(map.get('pause')?.disabledReason).toBe('Power state not observed');
		expect(map.get('resume')).toBeUndefined();
		expect(map.get('shutdown')?.enabled).toBe(false);
		expect(map.get('shutdown')?.disabledReason).toBe('Power state not observed');
		expect(map.get('poweroff')?.enabled).toBe(false);
		expect(map.get('poweroff')?.disabledReason).toBe('Power state not observed');
		expect(map.get('restart')?.enabled).toBe(false);
		expect(map.get('restart')?.disabledReason).toBe('Power state not observed');
		expect(map.get('migrate')?.enabled).toBe(false);
		expect(map.get('migrate')?.disabledReason).toBe('Power state not observed');
		expect(map.get('delete')?.enabled).toBe(true);
	});

	it('orders actions consistently and partitions toolbar vs menu placement', () => {
		const actions = buildInstanceActions('running');
		expect(actions.map((action) => action.id)).toEqual([
			'open',
			'console',
			'start',
			'pause',
			'restart',
			'shutdown',
			'poweroff',
			'migrate',
			'nmi',
			'delete'
		]);
		const map = byId(actions);
		for (const id of ['open', 'console', 'start', 'pause', 'restart', 'shutdown'] as const) {
			expect(map.get(id)?.placement).toBe('toolbar');
		}
		for (const id of ['poweroff', 'migrate', 'nmi', 'delete'] as const) {
			expect(map.get(id)?.placement).toBe('menu');
		}
	});

	it('hides the unsupported rename placeholder until B2/B4 provides a mutation', () => {
		for (const status of ['running', 'stopped', 'paused', 'unknown', 'error'] as const) {
			expect(
				hasActionId(resolveInstanceActions({ status, role: 'admin' }), 'rename')
			).toBe(false);
		}
	});

	it('swaps the single Pause/Resume action with the observed paused state', () => {
		expect(buildInstanceActions('paused').map((action) => action.id)).toEqual([
			'open',
			'console',
			'start',
			'resume',
			'restart',
			'shutdown',
			'poweroff',
			'migrate',
			'nmi',
			'delete'
		]);
	});

	it('gives identical availability for the same state/role/capability in shared contexts', () => {
		const first = resolveInstanceActions({ status: 'running', role: 'admin' });
		const second = resolveInstanceActions({ status: 'running', role: 'admin' });
		expect(second).toEqual(first);
	});
});

describe('resolveInstanceActions role, capability, and pending matrix', () => {
	it('disables mutations for viewer role while keeping navigation/console rules', () => {
		const actions = resolveInstanceActions({ status: 'running', role: 'viewer' });
		const map = byId(actions);
		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(true);
		for (const id of ['start', 'pause', 'restart', 'shutdown', 'poweroff', 'migrate', 'delete'] as const) {
			expect(map.get(id)?.enabled).toBe(false);
			expect(map.get(id)?.disabledReason).toBe('Requires operator or admin role');
		}
		expect(hasActionId(actions, 'rename')).toBe(false);
	});

	it('distinguishes an unresolved role check from a missing role hint', () => {
		const pending = byId(resolveInstanceActions({ status: 'running', role: null, roleResolved: false }));
		for (const id of ['start', 'pause', 'restart', 'shutdown', 'poweroff', 'migrate', 'delete'] as const) {
			expect(pending.get(id)?.enabled).toBe(false);
			expect(pending.get(id)?.disabledReason).toBe('Checking permissions...');
		}
		expect(pending.get('open')?.enabled).toBe(true);
		expect(pending.get('console')?.enabled).toBe(true);
	});

	it('fails conservatively when role is missing or unrecognized', () => {
		for (const role of [undefined, null, '', 'mystery'] as const) {
			const map = byId(resolveInstanceActions({ status: 'stopped', role }));
			expect(map.get('start')?.enabled).toBe(false);
			expect(map.get('start')?.disabledReason).toBe('Role not confirmed; sign in again');
			expect(map.get('pause')?.enabled).toBe(false);
			expect(map.get('pause')?.disabledReason).toBe('Role not confirmed; sign in again');
			expect(map.get('delete')?.enabled).toBe(false);
			expect(map.get('delete')?.disabledReason).toBe('Role not confirmed; sign in again');
			expect(map.get('open')?.enabled).toBe(true);
		}
	});

	it('allows operator and admin mutation actions', () => {
		for (const role of ['operator', 'admin'] as const) {
			const map = byId(resolveInstanceActions({ status: 'running', role }));
			expect(map.get('pause')?.enabled).toBe(true);
			expect(map.get('shutdown')?.enabled).toBe(true);
			expect(map.get('delete')?.enabled).toBe(true);
			expect(map.get('migrate')?.enabled).toBe(true);
			expect(map.get('nmi')?.enabled).toBe(role === 'admin');
			expect(map.get('nmi')?.disabledReason).toBe(role === 'admin' ? undefined : 'Requires admin role');
		}
	});

	it('gates NMI to admins and running instances', () => {
		const adminRunning = byId(resolveInstanceActions({ status: 'running', role: 'admin' }));
		expect(adminRunning.get('nmi')?.enabled).toBe(true);
		expect(adminRunning.get('nmi')?.placement).toBe('menu');
		expect(adminRunning.get('nmi')?.disabledReason).toBeUndefined();

		for (const role of ['operator', 'viewer'] as const) {
			const map = byId(resolveInstanceActions({ status: 'running', role }));
			expect(map.get('nmi')?.enabled).toBe(false);
			expect(map.get('nmi')?.disabledReason).toBe('Requires admin role');
		}
		const unresolved = byId(
			resolveInstanceActions({ status: 'running', role: null, roleResolved: false })
		);
		expect(unresolved.get('nmi')?.disabledReason).toBe('Checking permissions...');
		const unknown = byId(resolveInstanceActions({ status: 'running', role: 'mystery' }));
		expect(unknown.get('nmi')?.disabledReason).toBe('Role not confirmed; sign in again');

		for (const status of ['stopped', 'paused', 'error'] as const) {
			const map = byId(resolveInstanceActions({ status, role: 'admin' }));
			expect(map.get('nmi')?.enabled).toBe(false);
			expect(map.get('nmi')?.disabledReason).toBe('Instance is not running');
		}
		const unobserved = byId(resolveInstanceActions({ status: 'unknown', role: 'admin' }));
		expect(unobserved.get('nmi')?.enabled).toBe(false);
		expect(unobserved.get('nmi')?.disabledReason).toBe('Power state not observed');
	});

	it('respects explicit false capabilities and lets them override state reasons', () => {
		const map = byId(
			resolveInstanceActions({
				status: 'unknown',
				role: 'operator',
				capabilities: { manage: false, console: false, migrate: false }
			})
		);
		expect(map.get('start')?.enabled).toBe(false);
		expect(map.get('start')?.disabledReason).toBe('Lifecycle actions are unavailable for this session');
		expect(map.get('pause')?.disabledReason).toBe('Lifecycle actions are unavailable for this session');
		expect(map.get('console')?.disabledReason).toBe('Console is unavailable for this instance');
		expect(map.get('migrate')?.disabledReason).toBe('Migration is unavailable for this instance');
		expect(map.get('open')?.enabled).toBe(true);
	});

	it('does not let a stale true capability or role override an unknown observation', () => {
		const map = byId(
			resolveInstanceActions({
				status: 'unknown',
				role: 'operator',
				capabilities: { manage: true, console: true, migrate: true }
			})
		);
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('console')?.disabledReason).toBe('Power state not observed');
		expect(map.get('shutdown')?.disabledReason).toBe('Power state not observed');
		expect(map.get('migrate')?.disabledReason).toBe('Power state not observed');
		expect(map.get('delete')?.enabled).toBe(true);
	});

	it('disables every action while an operation is pending, including repeat submissions', () => {
		const map = byId(
			resolveInstanceActions({ status: 'running', role: 'admin', pendingAction: 'shutdown' })
		);
		for (const action of map.values()) {
			expect(action.enabled).toBe(false);
			expect(action.disabledReason).toBeTruthy();
		}
		expect(map.get('shutdown')?.disabledReason).toBe('Shutdown in progress');
		expect(map.get('shutdown')?.pending).toBe(true);
		expect(map.get('pause')?.pending).toBeUndefined();
		expect(map.get('poweroff')?.disabledReason).toBe('Wait for shutdown to finish');
	});

	it('marks the in-flight Pause/Resume action as pending with a spinner reason', () => {
		const pause = byId(
			resolveInstanceActions({ status: 'running', role: 'admin', pendingAction: 'pause' })
		);
		expect(pause.get('pause')?.pending).toBe(true);
		expect(pause.get('pause')?.disabledReason).toBe('Pause in progress');

		const resume = byId(
			resolveInstanceActions({ status: 'paused', role: 'admin', pendingAction: 'resume' })
		);
		expect(resume.get('resume')?.pending).toBe(true);
		expect(resume.get('resume')?.disabledReason).toBe('Resume in progress');
	});

	it('normalizes pending API action aliases (stop -> Shutdown)', () => {
		const map = byId(
			resolveInstanceActions({ status: 'running', role: 'admin', pendingAction: 'stop' })
		);
		expect(map.get('shutdown')?.disabledReason).toBe('Shutdown in progress');
		expect(map.get('shutdown')?.pending).toBe(true);
	});
});
