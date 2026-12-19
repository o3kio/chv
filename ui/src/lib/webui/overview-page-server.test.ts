import { describe, expect, it, vi } from 'vitest';

async function importRootLoad(options: { browser: boolean }) {
	vi.resetModules();
	const loadOverview = vi.fn().mockResolvedValue({});
	vi.doMock('$app/env', () => ({ browser: options.browser }));
	vi.doMock('#lib/api/client.ts', () => ({
		getStoredToken: vi.fn().mockReturnValue('token-123')
	}));
	vi.doMock('#lib/bff/overview.ts', () => ({ loadOverview }));
	const route = await import('../../routes/+page');
	return { load: route.load, loadOverview };
}

describe('overview page load', () => {
	it('returns a loading placeholder during the server-side pass without fetching', async () => {
		const { load, loadOverview } = await importRootLoad({ browser: false });
		const result = (await load({} as unknown as import('../../routes/$types').PageLoadEvent)) as any;
		expect(result.overview.state).toBe('loading');
		expect(loadOverview).not.toHaveBeenCalled();
	});

	it('does not fetch or track route state during browser preloading', async () => {
		const { load, loadOverview } = await importRootLoad({ browser: true });
		const result = (await load({} as unknown as import('../../routes/$types').PageLoadEvent)) as any;
		expect(result.overview.state).toBe('loading');
		expect(loadOverview).not.toHaveBeenCalled();
	});
});
