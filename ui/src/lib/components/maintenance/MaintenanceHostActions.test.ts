import { render, screen, cleanup, fireEvent, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import MaintenanceHostActions from './MaintenanceHostActions.svelte';
import { getNode, getNodeRehome, mutateNode } from '#lib/bff/nodes.ts';
import { BFFError } from '#lib/bff/client.ts';
import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import type { MaintenanceHostView } from '#lib/webui/maintenance.ts';
import type { GetNodeRehomeResponse } from '#lib/bff/types.ts';

vi.mock('#lib/bff/nodes.ts', () => ({
	getNode: vi.fn(),
	getNodeRehome: vi.fn(),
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

const EMPTY_REHOME = {
	node_id: 'node-1',
	summary: {
		unresolved_plan: false,
		unresolved_plan_id: null,
		unresolved_plan_state: null,
		blocks_maintenance_entry: false,
		plan_count: 0,
		returned_plan_count: 0,
		blocked_entry_count: 0,
		needs_attention_entry_count: 0,
		in_flight_entry_count: 0,
		non_terminal_migration_count: 0
	},
	limit: 20,
	truncated: false,
	plans: []
};

const BLOCKED_REHOME = {
	node_id: 'node-1',
	summary: {
		unresolved_plan: true,
		unresolved_plan_id: 'plan-1',
		unresolved_plan_state: 'Blocked',
		blocks_maintenance_entry: true,
		plan_count: 1,
		returned_plan_count: 1,
		blocked_entry_count: 1,
		needs_attention_entry_count: 0,
		in_flight_entry_count: 0,
		non_terminal_migration_count: 0
	},
	limit: 20,
	truncated: false,
	plans: [
		{
			plan_id: 'plan-1',
			node_id: 'node-1',
			target_node_id: 'node-2',
			state: 'Blocked',
			allow_workload_stop: false,
			requested_by: 'u-ops',
			requested_at: '2026-12-26T10:00:00Z',
			reason: 'kernel upgrade',
			operation_id: 'op-plan-1',
			refusal_code: 'MIGRATION_DEST_CAPACITY',
			refusal_reason: 'destination lacks memory headroom',
			error_message: null,
			generation: 2,
			node_empty_proof: {
				present: false,
				observed_at_ms: null,
				recorded_at: null,
				fresh_until_ms: null,
				evidence: null,
				evidence_truncated: false
			},
			cancel_requested_at: null,
			cancel_requested_by: null,
			cancel_reason: null,
			cancelled_at: null,
			cancelled_by: null,
			resolved_at: null,
			resolved_by: null,
			resolution_reason: null,
			resumed_at: null,
			resumed_by: null,
			resume_reason: null,
			updated_by: 'u-ops',
			created_at: '2026-12-26T10:00:00Z',
			updated_at: '2026-12-26T10:01:00Z',
			completed_at: null,
			entry_count: 1,
			returned_entry_count: 1,
			entries_truncated: false,
			entries: [
				{
					plan_id: 'plan-1',
					vm_id: 'vm-1',
					state: 'Blocked',
					destination_node_id: null,
					migration_id: null,
					operation_id: null,
					placement_generation: null,
					source_expected_vm_version: null,
					destination_expected_vm_version: null,
					handoff_epoch: null,
					preflight_report: { present: true, report: { eligible: false }, truncated: false },
					refusal_code: 'MIGRATION_CPU_INCOMPATIBLE',
					refusal_reason: 'cpu_baseline mismatch',
					error_message: null,
					requested_by: 'u-ops',
					updated_by: 'u-ops',
					resolved_at: null,
					resolved_by: null,
					resolution_reason: null,
					cancelled_at: null,
					cancelled_by: null,
					cancel_reason: null,
					started_at: null,
					completed_at: null,
					created_at: '2026-12-26T10:00:00Z',
					updated_at: '2026-12-26T10:00:00Z',
					generation: 1
				}
			]
		}
	]
};

function mockMutationSuccess() {
	vi.mocked(mutateWithRefresh).mockImplementation(async (fn: () => Promise<unknown>) => fn());
}

describe('MaintenanceHostActions', () => {
	beforeEach(() => {
		vi.mocked(getNode).mockReset().mockResolvedValue(NODE_DETAIL as never);
		vi.mocked(getNodeRehome).mockReset().mockResolvedValue(EMPTY_REHOME as never);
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
		expect(screen.getByText(/explicit operator trigger for a bounded control-plane re-home plan/i)).toBeTruthy();
		expect(screen.getByText(/never start a plan/i)).toBeTruthy();
		expect(screen.getByText(/Enter maintenance forces only with a reason/i)).toBeTruthy();
		expect(screen.getByText(/persisted re-home\/drain status blocks entry/i)).toBeTruthy();
		expect(screen.getByText(/Drain host defaults to no stop opt-in/i)).toBeTruthy();
		expect(
			screen.getByText(/failed\/rolled-back\/cancelled outcomes are neither migrated nor stopped/i)
		).toBeTruthy();
		expect(screen.getByText(/legacy hosts stop affected instances/i)).toBeTruthy();
		expect(screen.getByText(/Exit maintenance requires fresh host evidence/i)).toBeTruthy();
		expect(screen.getByText(/plan cancel, resume, or retry controls are not exposed/i)).toBeTruthy();
		expect(screen.getAllByText('Requires operator or admin role')).toHaveLength(2);
		for (const button of screen.getAllByRole('button', { name: /Drain host/i })) {
			expect((button as HTMLButtonElement).disabled).toBe(true);
		}
		// Re-home plan status is a viewer-readable persisted status surface.
		const rehomeButton = screen.getByRole('button', {
			name: 'Re-home status for hv-01'
		}) as HTMLButtonElement;
		expect(rehomeButton.disabled).toBe(false);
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
			within(dialog).getByLabelText(
				/On core-managed hosts, stop opt-in explicitly stops only preflight-refused or Blocked instances/i
			)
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

	it('loads read-only persisted re-home status on demand without exposing plan mutations', async () => {
		vi.mocked(getNodeRehome).mockResolvedValueOnce(BLOCKED_REHOME as never);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'viewer', roleResolved: true }
		});
		await fireEvent.click(
			screen.getByRole('button', { name: 'Re-home status for hv-01' })
		);
		const status = await screen.findByTestId('rehome-status-node-1');
		expect(await within(status).findByText(/Unresolved plan plan-1 \(Blocked\)/)).toBeTruthy();
		expect(within(status).getByText(/Enter maintenance is blocked for this host/i)).toBeTruthy();
		expect(within(status).getByText(/unresolved plan \(plan-1 · Blocked\)/)).toBeTruthy();
		expect(within(status).getByText(/Reason: kernel upgrade/)).toBeTruthy();
		expect(within(status).getByText(/Target host: node-2/)).toBeTruthy();
		expect(within(status).getByText(/MIGRATION_DEST_CAPACITY/)).toBeTruthy();
		expect(within(status).getByTestId('rehome-entry').textContent).toContain('vm-1 · Blocked');
		expect(within(status).getByTestId('rehome-entry').textContent).toContain(
			'MIGRATION_CPU_INCOMPATIBLE'
		);
		expect(within(status).getByText(/never predicts or optimistically applies/i)).toBeTruthy();
		expect(within(status).queryByRole('button', { name: /cancel|resume|retry/i })).toBeNull();
		expect(getNodeRehome).toHaveBeenCalledWith('node-1', 'test-token');
	});

	it('shows a re-home status load failure without inventing an empty plan state', async () => {
		vi.mocked(getNodeRehome).mockRejectedValueOnce(
			new BFFError('re-home store unavailable', 503, 'REHOME_UNAVAILABLE')
		);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(
			screen.getByRole('button', { name: 'Re-home status for hv-01' })
		);
		const status = await screen.findByTestId('rehome-status-node-1');
		const alert = await within(status).findByRole('alert');
		expect(alert.textContent).toContain('REHOME_UNAVAILABLE');
		expect(alert.textContent).toContain('re-home store unavailable');
		expect(within(status).queryByText(/No unresolved re-home plan/)).toBeNull();
	});

	it('prefetches persisted re-home status in the enter-maintenance dialog and cancel does not mutate', async () => {
		vi.mocked(getNodeRehome).mockResolvedValue(BLOCKED_REHOME as never);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		const dialog = await screen.findByRole('dialog');
		expect(
			await within(dialog).findByText(
				/blocks Enter maintenance: unresolved plan \(plan-1 · Blocked\)/i
			)
		).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));
		expect(mutateNode).not.toHaveBeenCalled();
		expect(screen.queryByRole('dialog')).toBeNull();
		const status = screen.getByTestId('rehome-status-node-1');
		expect(within(status).getByText(/Unresolved plan plan-1 \(Blocked\)/)).toBeTruthy();
	});

	it('explains non-terminal migration blocks without inventing an unresolved plan', async () => {
		vi.mocked(getNodeRehome).mockResolvedValue({
			...EMPTY_REHOME,
			summary: {
				...EMPTY_REHOME.summary,
				blocks_maintenance_entry: true,
				non_terminal_migration_count: 1
			},
			plans: []
		} as never);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		const dialog = await screen.findByRole('dialog');
		expect(
			await within(dialog).findByText(
				/blocks Enter maintenance: non-terminal migrations \(1\)/i
			)
		).toBeTruthy();
		expect(within(dialog).queryByText(/unresolved plan/i)).toBeNull();
	});

	it('explains needs-attention entry blocks without inventing a plan or migration', async () => {
		vi.mocked(getNodeRehome).mockResolvedValue({
			...EMPTY_REHOME,
			summary: {
				...EMPTY_REHOME.summary,
				blocks_maintenance_entry: true,
				needs_attention_entry_count: 1
			},
			plans: []
		} as never);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		const dialog = await screen.findByRole('dialog');
		expect(
			await within(dialog).findByText(
				/blocks Enter maintenance: plan entries needing attention \(1\)/i
			)
		).toBeTruthy();
		expect(within(dialog).queryByText(/unresolved plan/i)).toBeNull();
		expect(within(dialog).queryByText(/non-terminal migration/i)).toBeNull();
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));
		const status = screen.getByTestId('rehome-status-node-1');
		expect(within(status).getByText(/Enter maintenance is blocked for this host/i)).toBeTruthy();
		expect(within(status).getByText(/plan entries needing attention \(1\)/i)).toBeTruthy();
	});

	it('renders node-empty proof evidence truncation next to proof metadata', async () => {
		const proofTruncated = {
			...BLOCKED_REHOME,
			summary: {
				...BLOCKED_REHOME.summary,
				unresolved_plan: false,
				unresolved_plan_id: null,
				unresolved_plan_state: null,
				blocks_maintenance_entry: false
			},
			plans: [
				{
					...BLOCKED_REHOME.plans[0],
					state: 'Completed',
					node_empty_proof: {
						present: true,
						observed_at_ms: 1798279200000,
						recorded_at: '2026-12-26T10:05:00Z',
						fresh_until_ms: 1798282800000,
						evidence: { available: false, reason: 'evidence_not_valid_json' },
						evidence_truncated: true
					}
				}
			]
		};
		vi.mocked(getNodeRehome).mockResolvedValueOnce(proofTruncated as never);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Re-home status for hv-01' }));
		const status = await screen.findByTestId('rehome-status-node-1');
		expect(await within(status).findByText(/Node-empty proof recorded/i)).toBeTruthy();
		expect(
			within(status).getByText(/Node-empty proof evidence is truncated or redacted/i)
		).toBeTruthy();
	});

	it('does not leak the enter-maintenance notice into drain or remove dialogs', async () => {
		vi.mocked(getNodeRehome).mockResolvedValue(BLOCKED_REHOME as never);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'admin', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		let dialog = await screen.findByRole('dialog');
		await within(dialog).findByText(/blocks Enter maintenance: unresolved plan/i);
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));

		await fireEvent.click(screen.getAllByRole('button', { name: /Remove host/i })[0]);
		dialog = await screen.findByRole('dialog');
		expect(within(dialog).queryByText(/blocks Enter maintenance/i)).toBeNull();
		expect(within(dialog).queryByText(/Checking persisted re-home status/i)).toBeNull();
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));

		await fireEvent.click(screen.getAllByRole('button', { name: /^Drain host$/ })[0]);
		dialog = await screen.findByRole('dialog');
		expect(within(dialog).queryByText(/blocks Enter maintenance/i)).toBeNull();
		expect(within(dialog).queryByText(/Checking persisted re-home status/i)).toBeNull();
	});

	it('shows a dialog loading state instead of a stale cached re-home summary', async () => {
		let resolveSecond!: (value: GetNodeRehomeResponse) => void;
		vi.mocked(getNodeRehome)
			.mockResolvedValueOnce(BLOCKED_REHOME as never)
			.mockImplementationOnce(
				() =>
					new Promise<GetNodeRehomeResponse>((resolve) => {
						resolveSecond = resolve;
					})
			);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Re-home status for hv-01' }));
		await screen.findByText(/Unresolved plan plan-1 \(Blocked\)/);

		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		const dialog = await screen.findByRole('dialog');
		expect(
			await within(dialog).findByText(/Checking persisted re-home status/i)
		).toBeTruthy();
		expect(within(dialog).queryByText(/blocks Enter maintenance/i)).toBeNull();

		resolveSecond(EMPTY_REHOME as never);
		await waitFor(() =>
			expect(within(dialog).queryByText(/Checking persisted re-home status/i)).toBeNull()
		);
		expect(within(dialog).queryByText(/blocks Enter maintenance/i)).toBeNull();
	});

	it('keeps the persisted blocked plan visible after a DRAIN_BLOCKED enter-maintenance refusal', async () => {
		vi.mocked(getNodeRehome).mockResolvedValue(BLOCKED_REHOME as never);
		mockMutationSuccess();
		vi.mocked(mutateNode).mockRejectedValueOnce(
			new BFFError(
				'node node-1 cannot enter maintenance while unresolved re-home plan plan-1; cancel or resolve the re-home plan/migration explicitly',
				409,
				'DRAIN_BLOCKED'
			)
		);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'admin', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /Enter maintenance/i })[0]);
		const dialog = await screen.findByRole('dialog');
		await within(dialog).findByText(/blocks Enter maintenance/i);
		await within(dialog).findByText(/web-server \(vm-1\) — Running/);
		await fireEvent.click(
			within(dialog).getByLabelText(/Force maintenance while instances may still run/i)
		);
		await fireEvent.input(within(dialog).getByPlaceholderText(/kernel upgrade/i), {
			target: { value: 'kernel upgrade' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Enter maintenance$/ }));
		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('DRAIN_BLOCKED');
		expect(alert.textContent).toContain('unresolved re-home plan plan-1');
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
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('reloads persisted re-home status after drain without optimistically editing plan state', async () => {
		let resolveSecond!: () => void;
		vi.mocked(getNodeRehome)
			.mockResolvedValueOnce(EMPTY_REHOME as never)
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveSecond = () => resolve(BLOCKED_REHOME as never);
					})
			);
		render(MaintenanceHostActions, {
			props: { hosts: HOSTS, role: 'operator', roleResolved: true }
		});
		await fireEvent.click(screen.getAllByRole('button', { name: /^Drain host$/ })[0]);
		const dialog = await screen.findByRole('dialog');
		await within(dialog).findByText(/web-server \(vm-1\) — Running/);
		const status = screen.getByTestId('rehome-status-node-1');
		await within(status).findByText(/No unresolved re-home plan/);
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Drain host$/ }));

		await waitFor(() => expect(getNodeRehome).toHaveBeenCalledTimes(2));
		// While the post-action persisted read is still pending, no new plan
		// state is fabricated from the accepted mutation.
		expect(within(status).queryByText(/plan-1/)).toBeNull();
		resolveSecond!();
		expect(await within(status).findByText(/Unresolved plan plan-1 \(Blocked\)/)).toBeTruthy();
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
