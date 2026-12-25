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
import { liveState } from '#lib/stores/live-state.svelte.ts';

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
			snapshot_count: 1,
			platform_uuid: null as string | null,
			description: null as string | null,
			labels: {} as Record<string, string>
		}
	};
}

describe('vm detail page load generation exposure', () => {
	beforeEach(() => {
		clearCache();
		vi.mocked(getVm).mockReset();
	});

	it('maps the legacy configuration query alias to the Hardware tab', async () => {
		vi.mocked(getVm).mockResolvedValue(vmResponse(7) as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('configuration')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.currentTab).toBe('hardware');
		expect(result.detail.sections).toContainEqual({ id: 'hardware', label: 'Hardware' });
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

	it('carries description and labels into the detail model and configuration', async () => {
		const response = vmResponse(7);
		response.summary.description = 'Primary web frontend';
		response.summary.labels = { env: 'prod', tier: 'web' };
		vi.mocked(getVm).mockResolvedValue(response as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('summary')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.summary.description).toBe('Primary web frontend');
		expect(result.detail.summary.labels).toEqual({ env: 'prod', tier: 'web' });
		expect(result.detail.configuration).toContainEqual({
			label: 'Description',
			value: 'Primary web frontend'
		});
		expect(result.detail.configuration).toContainEqual({
			label: 'Labels',
			value: 'env=prod, tier=web'
		});
	});

	it('carries the read-only guest platform UUID into the detail model and configuration', async () => {
		const response = vmResponse(7);
		response.summary.platform_uuid = '550e8400-e29b-41d4-a716-446655440000';
		vi.mocked(getVm).mockResolvedValue(response as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('summary')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.summary.platform_uuid).toBe('550e8400-e29b-41d4-a716-446655440000');
		expect(result.detail.configuration).toContainEqual({
			label: 'Guest platform UUID',
			value: '550e8400-e29b-41d4-a716-446655440000'
		});
	});

	it('reports a missing guest platform UUID as unavailable rather than fabricating one', async () => {
		vi.mocked(getVm).mockResolvedValue(vmResponse(7) as any);

		const result = (await load({
			params: { id: 'vm-1' },
			url: createUrl('summary')
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.summary.platform_uuid).toBeNull();
		expect(result.detail.configuration).toContainEqual({
			label: 'Guest platform UUID',
			value: 'Not available',
			subtext: 'No guest platform UUID was reported by the control plane.'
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

	it('classifies 5xx and network failures as transient while preserving the current tab', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		vi.mocked(getVm).mockRejectedValueOnce(
			Object.assign(new Error('unavailable'), { status: 503, code: 'UNAVAILABLE' })
		);
		const transient = (await load({
			params: { id: 'vm-1' },
			url: createUrl('metrics')
		} as Parameters<typeof load>[0])) as any;
		expect(transient.detail).toMatchObject({
			state: 'error',
			currentTab: 'metrics',
			errorMessage: 'unavailable',
			errorKind: 'transient',
			errorStatus: 503
		});

		vi.mocked(getVm).mockRejectedValueOnce(
			Object.assign(new Error('network down'), { status: 0, code: 'NETWORK_ERROR' })
		);
		const network = (await load({
			params: { id: 'vm-1' },
			url: createUrl('events')
		} as Parameters<typeof load>[0])) as any;
		expect(network.detail).toMatchObject({
			state: 'error',
			currentTab: 'events',
			errorMessage: 'network down',
			errorKind: 'transient',
			errorStatus: 0
		});
		consoleError.mockRestore();
	});

	it('classifies 404 as not-found and other 4xx failures as definitive', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		vi.mocked(getVm).mockRejectedValueOnce(
			Object.assign(new Error('not found'), { status: 404, code: 'NOT_FOUND' })
		);
		const notFound = (await load({
			params: { id: 'vm-1' },
			url: createUrl('hardware')
		} as Parameters<typeof load>[0])) as any;
		expect(notFound.detail).toMatchObject({
			state: 'error',
			currentTab: 'hardware',
			errorMessage: 'not found',
			errorKind: 'not-found',
			errorStatus: 404
		});

		vi.mocked(getVm).mockRejectedValueOnce(
			Object.assign(new Error('bad request'), { status: 400, code: 'INVALID_ARGUMENT' })
		);
		const definitive = (await load({
			params: { id: 'vm-1' },
			url: createUrl('console')
		} as Parameters<typeof load>[0])) as any;
		expect(definitive.detail).toMatchObject({
			state: 'error',
			currentTab: 'console',
			errorMessage: 'bad request',
			errorKind: 'definitive',
			errorStatus: 400
		});
		consoleError.mockRestore();
	});

	it('classifies 408, 429, and non-4xx INVALID_RESPONSE as transient', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		const transientCases = [
			{ message: 'request timeout', status: 408, code: 'REQUEST_TIMEOUT', kind: 'transient' },
			{ message: 'rate limited', status: 429, code: 'RATE_LIMITED', kind: 'transient' },
			{ message: 'html response', status: 200, code: 'INVALID_RESPONSE', kind: 'transient' },
			{ message: 'bad request body', status: 400, code: 'INVALID_RESPONSE', kind: 'definitive' }
		];
		for (const { message, status, code, kind } of transientCases) {
			vi.mocked(getVm).mockRejectedValueOnce(Object.assign(new Error(message), { status, code }));
			const result = (await load({
				params: { id: 'vm-1' },
				url: createUrl('summary')
			} as Parameters<typeof load>[0])) as any;
			expect(result.detail).toMatchObject({
				state: 'error',
				currentTab: 'summary',
				errorMessage: message,
				errorKind: kind,
				errorStatus: status
			});
		}
		consoleError.mockRestore();
	});

	it('classifies cache invalidation and supersession rejections as transient while preserving the tab', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		let resolveVm!: (value: unknown) => void;
		vi.mocked(getVm).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveVm = resolve;
			}) as any
		);
		const pendingLoad = load({
			params: { id: 'vm-1' },
			url: createUrl('metrics')
		} as Parameters<typeof load>[0]);
		await vi.waitFor(() => expect(getVm).toHaveBeenCalledTimes(1));
		liveState.invalidateCache('vms:detail:vm-1');
		resolveVm(vmResponse(7));
		const invalidated = (await pendingLoad) as any;
		expect(invalidated.detail).toMatchObject({
			state: 'error',
			currentTab: 'metrics',
			errorMessage: 'Request was invalidated before it settled',
			errorKind: 'transient',
			errorStatus: null
		});

		vi.mocked(getVm).mockRejectedValueOnce(
			Object.assign(new Error('Request was superseded by a newer fetch for this key'), {
				code: 'CACHE_SUPERSEDED'
			})
		);
		const superseded = (await load({
			params: { id: 'vm-1' },
			url: createUrl('tasks')
		} as Parameters<typeof load>[0])) as any;
		expect(superseded.detail).toMatchObject({
			state: 'error',
			currentTab: 'tasks',
			errorMessage: 'Request was superseded by a newer fetch for this key',
			errorKind: 'transient',
			errorStatus: null
		});

		vi.mocked(getVm).mockRejectedValueOnce(
			Object.assign(new Error('invalid request'), { status: 400, code: 'INVALID_ARGUMENT' })
		);
		const definitive = (await load({
			params: { id: 'vm-1' },
			url: createUrl('console')
		} as Parameters<typeof load>[0])) as any;
		expect(definitive.detail).toMatchObject({
			state: 'error',
			currentTab: 'console',
			errorKind: 'definitive',
			errorStatus: 400
		});
		consoleError.mockRestore();
	});
});
