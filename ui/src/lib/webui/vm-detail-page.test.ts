import { beforeEach, describe, expect, it, vi } from 'vitest';
import { load } from '../../routes/vms/[id]/+page';
import { clearCache } from '#lib/stores/api-cache.svelte.ts';

vi.mock('#lib/bff/vms.ts', () => ({
	getVm: vi.fn(),
	getVmConsoleUrl: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('token-123')
}));

import { getVm } from '#lib/bff/vms.ts';

function createUrl(tab?: string) {
	const url = new URL('http://localhost/vms/vm-1');
	if (tab) url.searchParams.set('tab', tab);
	return url;
}

function vmResponse(desired_generation?: number) {
	return {
		summary: {
			vm_id: 'vm-1',
			name: 'vm-one',
			node_id: 'node-1',
			power_state: 'Stopped',
			desired_power_state: 'Stopped',
			desired_generation,
			observed_power_state: 'Stopped',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4 GiB',
			recent_tasks: [],
			attached_volumes: [],
			attached_nics: [],
			snapshot_count: 1
		}
	};
}

describe('vm detail page load generation exposure', () => {
	beforeEach(() => {
		clearCache();
		vi.mocked(getVm).mockReset();
	});

	it('carries desired_generation into the detail summary and configuration', async () => {
		vi.mocked(getVm).mockResolvedValue(vmResponse(7) as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('snapshots')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.summary.desired_generation).toBe(7);
		expect(result.detail.configuration).toContainEqual({
			label: 'Desired generation',
			value: '7'
		});
	});

	it('reports missing observed power as not observed instead of the projected value', async () => {
		const response = vmResponse(7);
		response.summary.observed_power_state = null as unknown as string;
		response.summary.power_state = 'Running';
		vi.mocked(getVm).mockResolvedValue(response as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('summary')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.configuration).toContainEqual({
			label: 'Power state',
			value: 'Not observed',
			subtext: 'No agent observation of runtime power state was recorded.'
		});
	});

	it('reports an explicit unknown power source as not observed regardless of projection', async () => {
		const response = vmResponse(7);
		response.summary.observed_power_state = 'Running';
		response.summary.power_state = 'Running';
		response.summary.power_state_source = 'unknown';
		vi.mocked(getVm).mockResolvedValue(response as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('summary')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.configuration).toContainEqual({
			label: 'Power state',
			value: 'Not observed',
			subtext: 'No agent observation of runtime power state was recorded.'
		});
	});

	it('reports missing generation as unavailable rather than fabricating a value', async () => {
		vi.mocked(getVm).mockResolvedValue(vmResponse(undefined) as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('snapshots')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.summary.desired_generation).toBeUndefined();
		expect(result.detail.configuration).toContainEqual({
			label: 'Desired generation',
			value: 'Not available',
			subtext: 'No desired-state generation was reported by the control plane.'
		});
	});
});
