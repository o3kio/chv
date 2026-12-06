import { describe, expect, it } from 'vitest';
import { buildInstanceActions } from '#lib/shell/instance-actions.ts';

describe('buildInstanceActions', () => {
	it('returns correct actions for a RUNNING instance', () => {
		const actions = buildInstanceActions('running');
		const map = new Map(actions.map((a) => [a.id, a]));

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(true);
		expect(map.get('start')?.enabled).toBe(false);
		expect(map.get('start')?.disabledReason).toBe('Already running');
		expect(map.get('shutdown')?.enabled).toBe(true);
		expect(map.get('poweroff')?.enabled).toBe(true);
		expect(map.get('poweroff')?.dangerous).toBe(true);
		expect(map.get('poweroff')?.requiresConfirmation).toBe(true);
		expect(map.get('restart')?.enabled).toBe(true);
		expect(map.get('rename')?.enabled).toBe(false);
		expect(map.get('delete')?.enabled).toBe(true);
		expect(map.get('delete')?.dangerous).toBe(true);
		expect(map.get('delete')?.requiresConfirmation).toBe(true);
	});

	it('returns correct actions for a STOPPED instance', () => {
		const actions = buildInstanceActions('stopped');
		const map = new Map(actions.map((a) => [a.id, a]));

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(false);
		expect(map.get('console')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('shutdown')?.enabled).toBe(false);
		expect(map.get('shutdown')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('poweroff')?.enabled).toBe(false);
		expect(map.get('poweroff')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('restart')?.enabled).toBe(false);
		expect(map.get('restart')?.disabledReason).toBe('Instance is stopped');
		expect(map.get('rename')?.enabled).toBe(false);
		expect(map.get('delete')?.enabled).toBe(true);
	});

	it('returns correct actions for an ERROR instance', () => {
		const actions = buildInstanceActions('error');
		const map = new Map(actions.map((a) => [a.id, a]));

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(false);
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('shutdown')?.enabled).toBe(false);
		expect(map.get('poweroff')?.enabled).toBe(true);
		expect(map.get('poweroff')?.dangerous).toBe(true);
		expect(map.get('restart')?.enabled).toBe(false);
		expect(map.get('delete')?.enabled).toBe(true);
	});

	it('returns correct actions for a PAUSED instance', () => {
		const actions = buildInstanceActions('paused');
		const map = new Map(actions.map((a) => [a.id, a]));

		expect(map.get('console')?.enabled).toBe(true);
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('shutdown')?.enabled).toBe(true);
		expect(map.get('poweroff')?.enabled).toBe(true);
		expect(map.get('restart')?.enabled).toBe(true);
	});

	it('keeps Start available for an UNKNOWN (unobserved) instance', () => {
		// #799: core-managed VMs report `actual_state='unknown'` because the
		// CP desired state is a projection, not an observation. The operator
		// must still be able to set the desired state.
		const actions = buildInstanceActions('unknown');
		const map = new Map(actions.map((a) => [a.id, a]));

		expect(map.get('open')?.enabled).toBe(true);
		expect(map.get('console')?.enabled).toBe(false);
		expect(map.get('console')?.disabledReason).toBe('Power state not observed');
		expect(map.get('start')?.enabled).toBe(true);
		expect(map.get('shutdown')?.enabled).toBe(false);
		expect(map.get('poweroff')?.enabled).toBe(false);
		expect(map.get('restart')?.enabled).toBe(false);
		expect(map.get('delete')?.enabled).toBe(true);
	});

	it('orders actions consistently', () => {
		const actions = buildInstanceActions('running');
		const ids = actions.map((a) => a.id);
		expect(ids).toEqual([
			'open',
			'console',
			'start',
			'shutdown',
			'poweroff',
			'restart',
			'rename',
			'delete'
		]);
	});
});
