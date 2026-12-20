import { beforeEach, describe, expect, it, vi } from 'vitest';
import { load } from '../../routes/nodes/[id]/+page';
import { clearCache } from '#lib/stores/api-cache.svelte.ts';

vi.mock('#lib/bff/nodes.ts', () => ({
	getNode: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('token-123')
}));

import { getNode } from '#lib/bff/nodes.ts';

function createUrl(tab?: string) {
	const url = new URL('http://localhost/nodes/node-1');
	if (tab) url.searchParams.set('tab', tab);
	return url;
}

describe('node detail page server load', () => {
	beforeEach(() => {
		clearCache();
		vi.mocked(getNode).mockReset();
	});

	it('returns ready state when getNode succeeds', async () => {
		const mockedGetNode = vi.mocked(getNode);
		mockedGetNode.mockResolvedValue({
			state: 'ready',
			summary: {
				node_id: 'node-1',
				name: 'node-one',
				cluster: 'cluster-a',
				state: 'online',
				health: 'healthy',
				version: '1.0.0',
				cpu: '8',
				memory: '32 GiB',
				storage: '1 TiB',
				network: '10 Gbps'
			},
			sections: [
				{ id: 'summary', label: 'Summary' },
				{ id: 'vms', label: 'Instances', count: 2 },
				{ id: 'tasks', label: 'Tasks', count: 1 },
				{ id: 'configuration', label: 'Configuration' }
			],
			hostedVms: [
				{
					vm_id: 'vm-1',
					name: 'vm-one',
					power_state: 'running',
					health: 'healthy',
					cpu: '2',
					memory: '4 GiB'
				}
			],
			recentTasks: [
				{
					task_id: 'task-1',
					status: 'succeeded',
					summary: 'Health check',
					operation: 'health_check',
					started_unix_ms: 1713000000000
				}
			],
			configuration: [
				{ label: 'Host ID', value: 'node-1' },
				{ label: 'Version', value: '1.0.0' }
			]
		} as import('#lib/bff/types.ts').GetNodeResponse);

		const result = (await load({
			params: { id: 'node-1' },
			url: createUrl('vms')
		} as Parameters<typeof load>[0])) as any;

		expect(mockedGetNode).toHaveBeenCalledWith({ node_id: 'node-1' }, 'token-123');
		expect(result.detail.state).toBe('ready');
		expect(result.detail.currentTab).toBe('vms');
		expect(result.detail.summary.node_id).toBe('node-1');
		expect(result.detail.summary.maintenance).toBeUndefined();
		expect(result.detail.hosted_vms).toHaveLength(1);
		expect(result.requestedNodeId).toBe('node-1');
	});

	it('preserves an explicit maintenance false from the node detail payload', async () => {
		const mockedGetNode = vi.mocked(getNode);
		mockedGetNode.mockResolvedValue({
			state: 'ready',
			summary: {
				node_id: 'node-2',
				name: 'node-two',
				cluster: 'cluster-a',
				state: 'online',
				health: 'healthy',
				version: '1.0.0',
				cpu: '8',
				memory: '32 GiB',
				storage: '1 TiB',
				network: '10 Gbps',
				maintenance: false
			}
		} as import('#lib/bff/types.ts').GetNodeResponse);

		const result = (await load({
			params: { id: 'node-2' },
			url: createUrl()
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.summary.maintenance).toBe(false);
	});

	it('returns error state when getNode throws', async () => {
		const mockedGetNode = vi.mocked(getNode);
		mockedGetNode.mockRejectedValue(new Error('BFF down'));

		const result = (await load({
			params: { id: 'node-1' },
			url: createUrl()
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.state).toBe('error');
		expect(result.detail.summary.node_id).toBe('node-1');
		expect(result.requestedNodeId).toBe('node-1');
	});

	it('defaults tab to summary when not provided', async () => {
		const mockedGetNode = vi.mocked(getNode);
		mockedGetNode.mockResolvedValue({
			state: 'ready',
			summary: {
				node_id: 'node-1',
				name: 'node-one',
				cluster: 'cluster-a',
				state: 'online',
				health: 'healthy',
				version: '1.0.0',
				cpu: '8',
				memory: '32 GiB',
				storage: '1 TiB',
				network: '10 Gbps'
			}
		} as import('#lib/bff/types.ts').GetNodeResponse);

		const result = (await load({
			params: { id: 'node-1' },
			url: createUrl()
		} as Parameters<typeof load>[0])) as any;

		expect(result.detail.currentTab).toBe('summary');
		expect(result.detail.sections.find((section: { id: string }) => section.id === 'vms')?.label).toBe(
			'Instances'
		);
		expect(result.detail.configuration).toEqual(
			expect.arrayContaining([
				{ label: 'Host ID', value: 'node-1' },
				{ label: 'CPU capacity', value: '8' },
				{ label: 'Memory capacity', value: '32 GiB' }
			])
		);
	});
});
