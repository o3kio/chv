import { render, screen, cleanup, fireEvent, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import MaintenanceHostActions from './MaintenanceHostActions.svelte';
import { getNode, mutateNode } from '#lib/bff/nodes.ts';
import { BFFError } from '#lib/bff/client.ts';
import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import type { MaintenanceHostView } from '#lib/webui/maintenance.ts';

vi.mock('#lib/bff/nodes.ts', () => ({
	getNode: vi.fn(),
	mutateNode: vi.fn()
}));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(),
	isMutationOutcomeError: vi.fn(() => false)
}));
vi.mock('#lib/stores/operation-outcome.svelte.ts', () => ({
	operationOutcomes: { byKey: vi.fn(() => null) }
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));

const HOSTS: MaintenanceHostView[] = [
	{ node_id: 'node-1', name: 'hv-01', state: 'TenantReady', maintenance: false },
	{ node_id: 'node-2', name: 'hv-02', state: 'In maintenance', maintenance: true }
];

const NODE_DETAIL = {
	state: 'ready',
	summary: {},
	sections: [],
	hostedVms: [
		{
			vm_id: 'vm-1',
			name: 'web-server',
			power_state: 'Running',
			observed_power_state: 'Running',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4 GB'
		}
	],
	recentTasks: [],
	configuration: []
};

function mockMutationSuccess() {
	vi.mocked(mutateWithRefresh).mockImplementation(async (fn: () => Promise<unknown>) => fn());
}

describe('MaintenanceHostActions', () => {
	beforeEach(() => {
		vi.mocked(getNode).mockReset().mockResolvedValue(NODE_DETAIL as never);
		vi.mocked(mutateNode)
			.mockReset()
			.mockResolvedValue({
				accepted: true,
				task_id: 'task-1',
				node_id: 'node-1',
				summary: 'accepted'
			});
		vi.mocked(mutateWithRefresh).mockReset();
		vi.mocked(isMutationOutcomeError).mockReset().mockReturnValue(false);
		vi.mocked(operationOutcomes.byKey).mockReset().mockReturnValue(undefined);
		mockMutationSuccess();
	});

	afterEach(() => {
		cleanup();
	});

	it('shows a hosts load failure instead of a no-hosts hint', () => {
		render(MaintenanceHostActions, {
			props: { hosts: [], role: 'operator', roleResolved: true, hostsError: true }
		});
		expect(screen.getByRole('alert').textContent).toContain('Hosts could not be loaded');
		expect(screen.queryByText('No live hosts are available for maintenance actions.')).toBeNull();
	});

	it('states host action limits and gates viewers with a visible role hint', () => {
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'viewer', roleResolved: true }
		});
		expect(screen.getByText(/no automatic evacuation or HA failover/i)).toBeTruthy();
		expect(screen.getByText(/Enter maintenance forces only with a reason/i)).toBeTruthy();
		expect(screen.getByText(/Drain host with the stop opt-in stops affected instances/i)).toBeTruthy();
		expect(screen.getByText(/Exit maintenance requires fresh host evidence/i)).toBeTruthy();
		expect(screen.getAllByText('Requires operator or admin role')).toHaveLength(2);
		for (const button of screen.getAllByRole('button', { name: /Drain host/i })) {
			expect((button as HTMLButtonElement).disabled).toBe(true);
		}
	});

	it('opens the shared drain dialog with real workloads and passes the stop opt-in', async () => {
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		expect(screen.queryByRole('button', { name: /Remove host/i })).toBeNull();
		await fireEvent.click(screen.getAllByRole('button', { name: /^Drain host$/ })[0]);

		const dialog = await screen.findByRole('dialog');
		expect(await within(dialog).findByText(/web-server \(vm-1\) — Running/)).toBeTruthy();
		await fireEvent.click(
			within(dialog).getByLabelText(/Allow CHV to stop affected instances/i)
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Drain host$/ }));

		await waitFor(() => expect(mutateNode).toHaveBeenCalled());
		expect(getNode).toHaveBeenCalledWith({ node_id: 'node-1' }, 'test-token');
		expect(mutateNode).toHaveBeenCalledWith(
			{
				node_id: 'node-1',
				action: 'drain',
				allow_workload_stop: true,
				force: false,
				reason: ''
			},
			'test-token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['nodes:'],
				throwOnRefreshFailure: true,
				operation: expect.objectContaining({
					action: 'drain',
					targetKind: 'node',
					targetId: 'node-1',
					targetLabel: 'hv-01'
				})
			})
		);
	});

	it('opens the shared enter-maintenance dialog and carries force plus reason', async () => {
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'admin', roleResolved: true }
		});
		expect(screen.getAllByRole('button', { name: /Remove host/i })).toHaveLength(2);
		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		const dialog = await screen.findByRole('dialog');
		await within(dialog).findByText(/web-server \(vm-1\) — Running/);
		await fireEvent.click(
			within(dialog).getByLabelText(/Force maintenance while instances may still run/i)
		);
		await fireEvent.input(within(dialog).getByPlaceholderText(/kernel upgrade/i), {
			target: { value: 'kernel upgrade' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Enter maintenance$/ }));

		await waitFor(() => expect(mutateNode).toHaveBeenCalled());
		expect(mutateNode).toHaveBeenCalledWith(
			{
				node_id: 'node-1',
				action: 'enter_maintenance',
				allow_workload_stop: false,
				force: true,
				reason: 'kernel upgrade'
			},
			'test-token'
		);
	});

	it('surfaces typed DRAIN_BLOCKED refusal and keeps the dialog open for retry', async () => {
		mockMutationSuccess();
		vi.mocked(mutateWithRefresh).mockRejectedValueOnce(
			new BFFError('node still has workload(s) that may run', 409, 'DRAIN_BLOCKED')
		);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /^Drain host$/ })[0]);
		const dialog = await screen.findByRole('dialog');
		await within(dialog).findByText(/web-server \(vm-1\) — Running/);
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Drain host$/ }));

		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('DRAIN_BLOCKED');
		expect(alert.textContent).toContain('workload(s)');
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('shows an ambiguous outcome notice inside the open dialog instead of behind the modal', async () => {
		const entry = {
			key: 'out-key',
			operationId: 'op-drain-1',
			phase: 'ambiguous' as const,
			action: 'drain',
			actionLabel: 'Drain host',
			targetKind: 'node',
			targetId: 'node-1',
			targetLabel: 'hv-01',
			message: 'Drain request outcome is unknown.',
			createdAt: 1,
			updatedAt: 2
		};
		vi.mocked(isMutationOutcomeError).mockReturnValueOnce(true);
		vi.mocked(operationOutcomes.byKey).mockImplementation((key) =>
			key === 'out-key' ? entry : undefined
		);
		vi.mocked(mutateWithRefresh).mockRejectedValueOnce(
			Object.assign(new Error('Drain request outcome is unknown.'), {
				outcomePhase: 'ambiguous',
				outcomeKey: 'out-key'
			})
		);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /^Drain host$/ })[0]);
		const dialog = await screen.findByRole('dialog');
		await within(dialog).findByText(/web-server \(vm-1\) — Running/);
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Drain host$/ }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('ambiguous');
		expect(notice.textContent).toContain('Drain request outcome is unknown.');
		expect(notice.textContent).toContain('Check task history and current inventory before retrying');
		expect(within(dialog).getByTestId('operation-reconcile')).toBeTruthy();
		expect(screen.getAllByTestId('operation-outcome')).toHaveLength(1);
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('keeps pending state isolated per host row', async () => {
		let resolveRequest!: () => void;
		const pending = new Promise<void>((resolve) => {
			resolveRequest = resolve;
		});
		vi.mocked(mutateWithRefresh).mockImplementationOnce(async (fn: () => Promise<unknown>) => {
			await fn();
			await pending;
			return { accepted: true };
		});
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		const pauseButtons = screen.getAllByRole('button', {
			name: /Pause scheduling/i
		}) as HTMLButtonElement[];
		await fireEvent.click(pauseButtons[0]);
		await waitFor(() => expect(pauseButtons[0].disabled).toBe(true));
		expect(screen.getByText(/Action in progress \(scheduling pause\)/)).toBeTruthy();
		expect(pauseButtons[1].disabled).toBe(false);
		resolveRequest();
		await waitFor(() => expect(pauseButtons[0].disabled).toBe(false));
	});
});
