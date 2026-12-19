import { beforeEach, describe, expect, it, vi } from 'vitest';

const appState = vi.hoisted(() => ({
	page: {
		url: new URL('http://localhost/vms/vm-1?migrate=1&tab=console'),
		state: { from: 'test' }
	}
}));

vi.mock('$app/state', () => appState);
vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

import { goto } from '$app/navigation';
import { clearMigrateQuery } from './vm-detail-migration.ts';

describe('clearMigrateQuery', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		appState.page.url = new URL('http://localhost/vms/vm-1?migrate=1&tab=console');
		appState.page.state = { from: 'test' };
	});

	it('uses non-shallow SvelteKit replace navigation and preserves other query params and page state', async () => {
		await clearMigrateQuery();
		expect(goto).toHaveBeenCalledTimes(1);
		const [url, options] = vi.mocked(goto).mock.calls[0];
		expect(String(url)).toBe('http://localhost/vms/vm-1?tab=console');
		expect(options).toMatchObject({
			replace: true,
			reset: false,
			state: { from: 'test' }
		});
		expect(options?.shallow).toBeUndefined();
	});

	it('does nothing when the migrate flag is absent', async () => {
		appState.page.url = new URL('http://localhost/vms/vm-1');
		await clearMigrateQuery();
		expect(goto).not.toHaveBeenCalled();
	});
});
