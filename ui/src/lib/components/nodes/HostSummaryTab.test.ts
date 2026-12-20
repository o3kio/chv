import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import HostSummaryTab from './HostSummaryTab.svelte';
import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';

function makeDetail(
	maintenance: boolean | undefined,
	recentTasks: NodeDetailModel['recent_tasks'] = []
): NodeDetailModel {
	return {
		state: 'ready',
		currentTab: 'summary',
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
			maintenance,
			scheduling: true,
			metadata_received_at_ms: null
		},
		sections: [{ id: 'summary', label: 'Summary' }],
		hosted_vms: [],
		recent_tasks: recentTasks,
		configuration: []
	};
}

function maintenanceProperty(): HTMLElement {
	const summaryCard = screen.getByText('Host summary').closest('section')!;
	const label = within(summaryCard).getByText('Maintenance', { selector: 'span' });
	return label.parentElement!;
}

describe('HostSummaryTab', () => {
	afterEach(() => cleanup());

	it('shows Not available with an explanation when maintenance is missing', () => {
		render(HostSummaryTab, {
			props: { detail: makeDetail(undefined), nowMs: 1_000, receivedAtMs: null }
		});
		const property = maintenanceProperty();
		expect(within(property).getByText('Not available')).toBeTruthy();
		expect(
			within(property).getByText('The host detail endpoint did not report a maintenance state.')
		).toBeTruthy();
	});

	it('renders explicit false as Off and explicit true as On', async () => {
		const { rerender } = render(HostSummaryTab, {
			props: { detail: makeDetail(false), nowMs: 1_000, receivedAtMs: null }
		});
		expect(within(maintenanceProperty()).getByText('Off')).toBeTruthy();

		await rerender({ detail: makeDetail(true), nowMs: 1_000, receivedAtMs: null });
		expect(within(maintenanceProperty()).getByText('On')).toBeTruthy();
	});

	it('shows AwaitingOperatorInput and RetryPending tasks as active operations', async () => {
		const { rerender } = render(HostSummaryTab, {
			props: {
				detail: makeDetail(true, [
					{
						task_id: 'task-1',
						status: 'AwaitingOperatorInput',
						summary: 'Resize disk',
						operation: 'ResizeDisk',
						started_unix_ms: 1
					}
				]),
				nowMs: 1_000,
				receivedAtMs: null
			}
		});
		const summaryCard = screen.getByText('Host summary').closest('section')!;
		expect(within(summaryCard).getByText('Resize disk (AwaitingOperatorInput)')).toBeTruthy();

		await rerender({
			detail: makeDetail(true, [
				{
					task_id: 'task-2',
					status: 'RetryPending',
					summary: 'Drain host',
					operation: 'DrainNode',
					started_unix_ms: 2
				}
			]),
			nowMs: 1_000,
			receivedAtMs: null
		});
		expect(within(summaryCard).getByText('Drain host (RetryPending)')).toBeTruthy();
	});
});
