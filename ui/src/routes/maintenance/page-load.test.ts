import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));
vi.mock('#lib/bff/maintenance.ts', () => ({
	getMaintenance: vi.fn()
}));
vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

import { load } from './+page';
import { getMaintenance } from '#lib/bff/maintenance.ts';
import { listNodes } from '#lib/bff/nodes.ts';

describe('maintenance load partial failure', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('keeps maintenance data and reports hostsError when listNodes fails', async () => {
		const maintenance = { windows: [], nodes: [], pending_actions: 0 };
		vi.mocked(getMaintenance).mockResolvedValueOnce(maintenance);
		vi.mocked(listNodes).mockRejectedValueOnce(new Error('nodes unavailable'));
		vi.spyOn(console, 'error').mockImplementation(() => {});

		const result = await load({} as never);

		expect(result).toEqual({
			maintenance,
			error: false,
			hosts: [],
			hostsError: true
		});
	});
});
