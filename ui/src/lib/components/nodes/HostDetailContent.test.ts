import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import HostDetailContent from './HostDetailContent.svelte';
import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';

function makeDetail(
	recentTasks: NodeDetailModel['recent_tasks'],
	currentTab = 'tasks'
): NodeDetailModel {
	return {
		state: 'ready',
		currentTab,
		summary: {
			node_id: 'node-1',
			name: 'hv-01',
			cluster: 'default',
			state: 'online',
			health: 'healthy',
			version: 'v1.0.0',
			cpu: '16',
			memory: '64 GB',
			storage: '1 TB',
			network: '10 Gbps',
			maintenance: false,
			scheduling: true,
			metadata_received_at_ms: null
		},
		sections: [{ id: 'summary', label: 'Summary' }],
		hosted_vms: [],
		recent_tasks: recentTasks,
		configuration: []
	};
}

const STATUS_TASKS: NodeDetailModel['recent_tasks'] = [
	{
		task_id: 'task-rejected',
		status: 'Rejected',
		summary: 'Rejected operation',
		operation: 'DrainNode',
		started_unix_ms: 1,
		error_code: 'POLICY_REJECTED'
	},
	{
		task_id: 'task-retry',
		status: 'RetryPending',
		summary: 'Retry operation',
		operation: 'DrainNode',
		started_unix_ms: 2
	},
	{
		task_id: 'task-awaiting',
		status: 'AwaitingOperatorInput',
		summary: 'Awaiting operation',
		operation: 'DrainNode',
		started_unix_ms: 3
	},
	{
		task_id: 'task-succeeded',
		status: 'Succeeded',
		summary: 'Completed operation',
		operation: 'DrainNode',
		started_unix_ms: 4
	}
];

describe('HostDetailContent', () => {
	afterEach(() => cleanup());

	it('tones host task timeline badges with the shared task vocabulary', () => {
		render(HostDetailContent, {
			props: {
				detail: makeDetail(STATUS_TASKS),
				nowMs: 1_000,
				receivedAtMs: null
			}
		});

		const section = screen.getByText('Host tasks').closest('section')!;
		expect(within(section).getByText('Rejected').getAttribute('data-tone')).toBe('failed');
		expect(within(section).getByText('RetryPending').getAttribute('data-tone')).toBe('warning');
		expect(
			within(section).getByText('AwaitingOperatorInput').getAttribute('data-tone')
		).toBe('warning');
		expect(within(section).getByText('Succeeded').getAttribute('data-tone')).toBe('healthy');
	});
});
