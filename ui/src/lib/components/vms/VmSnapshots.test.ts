import { render, screen, cleanup, fireEvent, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/snapshots.ts', () => ({
	createSnapshot: vi.fn(),
	deleteSnapshot: vi.fn(),
	restoreSnapshot: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn() }
}));

import { createSnapshot, deleteSnapshot, restoreSnapshot } from '#lib/bff/snapshots.ts';
import { BFFError } from '#lib/bff/client.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import VmSnapshots from './VmSnapshots.svelte';

const SNAPSHOT = {
	snapshot_id: 'snap-1',
	vm_id: 'vm-1',
	name: 'pre-upgrade',
	description: 'before upgrade',
	created_at: '2026-12-11T00:00:00Z',
	size_bytes: 1024,
	status: 'ready'
};

describe('VmSnapshots list rendering', () => {
	afterEach(() => {
		cleanup();
	});

	it('renders snapshot descriptions and handles an empty description gracefully', () => {
		render(VmSnapshots, {
			props: {
				vmId: 'vm-1',
				snapshots: [
					SNAPSHOT,
					{
						...SNAPSHOT,
						snapshot_id: 'snap-2',
						name: 'nightly',
						description: ''
					}
				]
			}
		});

		expect(screen.getByRole('columnheader', { name: 'Description' })).toBeTruthy();
		const rows = screen.getAllByTestId('inventory-row');
		expect(within(rows[0]!).getByText('before upgrade')).toBeTruthy();
		expect(within(rows[1]!).getByLabelText('No description').textContent).toBe('—');
	});
});

describe('VmSnapshots delete synchronous contract', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.mocked(deleteSnapshot).mockReset();
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	async function confirmDelete() {
		await fireEvent.click(screen.getByRole('button', { name: 'Delete snapshot' }));
		const dialog = await screen.findByRole('dialog', { name: 'Delete Snapshot' });
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Delete$/ }));
	}

	it('reloads snapshots, closes the dialog, and reports no ambiguous notice for the real delete response', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			snapshot_id: 'snap-1',
			summary: 'Snapshot snap-1 deleted'
		});
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await confirmDelete();

		await waitFor(() =>
			expect(deleteSnapshot).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', snapshot_id: 'snap-1' },
				'test-token'
			)
		);
		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(screen.queryByTestId('operation-outcome')).toBeNull();
		expect(toast.toasts.some((entry) => entry.type === 'error')).toBe(false);
		expect(operationOutcomes.entries).toHaveLength(0);
	});

	it('keeps the dialog open and skips reload when the post-delete refresh fails', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			snapshot_id: 'snap-1',
			summary: 'Snapshot snap-1 deleted'
		});
		vi.mocked(liveState.invalidateAndRefresh).mockRejectedValue(
			new Error('inventory unavailable')
		);
		const onRefreshSnapshots = vi.fn();
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await confirmDelete();

		const notice = await screen.findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('refresh-unknown');
		expect(notice.textContent).toContain('inventory unavailable');
		expect(onRefreshSnapshots).not.toHaveBeenCalled();
		expect(toast.toasts.some((entry) => entry.type === 'error')).toBe(true);
	});
});

describe('VmSnapshots restore generation fencing', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.mocked(deleteSnapshot).mockReset();
		vi.mocked(restoreSnapshot).mockReset();
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	async function confirmRestore() {
		await fireEvent.click(screen.getByRole('button', { name: 'Restore snapshot' }));
		const dialog = await screen.findByRole('dialog', { name: 'Restore Snapshot' });
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Restore$/ }));
	}

	it('sends the observed desired_generation as expected_generation', async () => {
		vi.mocked(restoreSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-restore-1',
			snapshot_id: 'snap-1',
			vm_id: 'vm-1',
			summary: 'Snapshot restore accepted for VM vm-1',
			next_refresh_path: '/v1/tasks/task-restore-1'
		});
		render(VmSnapshots, {
			props: { vmId: 'vm-1', desiredGeneration: 7, snapshots: [SNAPSHOT] }
		});

		await confirmRestore();

		await waitFor(() =>
			expect(restoreSnapshot).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', snapshot_id: 'snap-1', expected_generation: 7 },
				'test-token'
			)
		);
		await waitFor(() => expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1));
		expect(operationOutcomes.byOperationId('task-restore-1')?.phase).toBe('accepted-running');
		expect(screen.queryByTestId('snapshot-restore-error')).toBeNull();
	});

	it.each([undefined, 0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1])(
		'fails closed without calling the API for invalid desired_generation %s',
		async (generation) => {
			render(VmSnapshots, {
				props: { vmId: 'vm-1', desiredGeneration: generation, snapshots: [SNAPSHOT] }
			});

			await confirmRestore();

			const alert = await screen.findByTestId('snapshot-restore-error');
			expect(alert.textContent).toContain('desired generation');
			expect(restoreSnapshot).not.toHaveBeenCalled();
			expect(liveState.invalidateAndRefresh).not.toHaveBeenCalled();
			expect(toast.toasts.some((entry) => entry.type === 'success')).toBe(false);
			expect(screen.queryByTestId('operation-outcome')).toBeNull();
		}
	);

	it('surfaces a stale-generation conflict truthfully without reporting success', async () => {
		vi.mocked(restoreSnapshot).mockRejectedValue(
			new BFFError(
				'snapshot restore conflicts with the current VM generation',
				409,
				'CONFLICT'
			)
		);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', desiredGeneration: 7, snapshots: [SNAPSHOT] }
		});

		await confirmRestore();

		const alert = await screen.findByTestId('snapshot-restore-error');
		expect(alert.textContent).toContain('conflicts with the current VM generation');
		expect(screen.queryByTestId('operation-outcome')).toBeNull();
		expect(toast.toasts.some((entry) => entry.type === 'success')).toBe(false);
	});
});

describe('VmSnapshots mutation success refresh hooks', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.mocked(createSnapshot).mockReset();
		vi.mocked(deleteSnapshot).mockReset();
		vi.mocked(restoreSnapshot).mockReset();
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	async function confirmDelete() {
		await fireEvent.click(screen.getByRole('button', { name: 'Delete snapshot' }));
		const dialog = await screen.findByRole('dialog', { name: 'Delete Snapshot' });
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Delete$/ }));
	}

	async function confirmRestore() {
		await fireEvent.click(screen.getByRole('button', { name: 'Restore snapshot' }));
		const dialog = await screen.findByRole('dialog', { name: 'Restore Snapshot' });
		await fireEvent.click(within(dialog).getByRole('button', { name: /^Restore$/ }));
	}

	async function submitCreate() {
		await fireEvent.click(screen.getByRole('button', { name: /Create Snapshot/ }));
		const dialog = await screen.findByRole('dialog', { name: 'Create Snapshot' });
		await fireEvent.input(within(dialog).getByLabelText('Name'), {
			target: { value: 'pre-upgrade' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Create Snapshot' }));
	}

	it('reloads snapshots after create succeeds', async () => {
		vi.mocked(createSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-create-1',
			snapshot_id: 'snap-2',
			vm_id: 'vm-1',
			summary: "Snapshot 'pre-upgrade' creation accepted for VM vm-1",
			next_refresh_path: '/v1/tasks/task-create-1'
		});
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await submitCreate();

		await waitFor(() =>
			expect(createSnapshot).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', name: 'pre-upgrade', description: '' },
				'test-token'
			)
		);
		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('sends the trimmed description and never a client-controlled includes_memory flag', async () => {
		vi.mocked(createSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-create-1',
			snapshot_id: 'snap-2',
			vm_id: 'vm-1',
			summary: "Snapshot 'pre-upgrade' creation accepted for VM vm-1",
			next_refresh_path: '/v1/tasks/task-create-1'
		});
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await fireEvent.click(screen.getByRole('button', { name: /Create Snapshot/ }));
		const dialog = await screen.findByRole('dialog', { name: 'Create Snapshot' });
		expect(within(dialog).queryByRole('checkbox')).toBeNull();
		expect(within(dialog).queryByText(/include memory state/i)).toBeNull();
		expect(
			within(dialog).getByText(
				'VM snapshots include guest memory and device state; there is no memory-less snapshot option.'
			)
		).toBeTruthy();
		await fireEvent.input(within(dialog).getByLabelText('Name'), {
			target: { value: '  pre-upgrade  ' }
		});
		await fireEvent.input(within(dialog).getByLabelText('Description'), {
			target: { value: '  before upgrade checkpoint  ' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Create Snapshot' }));

		await waitFor(() => expect(createSnapshot).toHaveBeenCalledTimes(1));
		const [request, token] = vi.mocked(createSnapshot).mock.calls[0]!;
		expect(token).toBe('test-token');
		expect(request).toEqual({
			vm_id: 'vm-1',
			name: 'pre-upgrade',
			description: 'before upgrade checkpoint'
		});
		expect(Object.keys(request).sort()).toEqual(['description', 'name', 'vm_id']);
		expect('includes_memory' in request).toBe(false);
		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
	});

	it('keeps the create dialog open and skips onCreated when refresh fails', async () => {
		vi.mocked(createSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-create-1',
			snapshot_id: 'snap-2',
			vm_id: 'vm-1',
			summary: "Snapshot 'pre-upgrade' creation accepted for VM vm-1",
			next_refresh_path: '/v1/tasks/task-create-1'
		});
		vi.mocked(liveState.invalidateAndRefresh).mockRejectedValue(
			new Error('inventory unavailable')
		);
		const onRefreshSnapshots = vi.fn();
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await submitCreate();

		await waitFor(() =>
			expect(toast.toasts.some((entry) => entry.type === 'error')).toBe(true)
		);
		const dialog = screen.getByRole('dialog', { name: 'Create Snapshot' });
		expect((within(dialog).getByLabelText('Name') as HTMLInputElement).value).toBe(
			'pre-upgrade'
		);
		expect(onRefreshSnapshots).not.toHaveBeenCalled();
		expect(operationOutcomes.entries[0]).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'inventory unavailable'
		});
	});

	it('reloads snapshots after synchronous delete succeeds', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			snapshot_id: 'snap-1',
			summary: 'Snapshot snap-1 deleted'
		});
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await confirmDelete();

		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('reloads snapshots after restore succeeds', async () => {
		vi.mocked(restoreSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-restore-1',
			snapshot_id: 'snap-1',
			vm_id: 'vm-1',
			summary: 'Snapshot restore accepted for VM vm-1',
			next_refresh_path: '/v1/tasks/task-restore-1'
		});
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: {
				vmId: 'vm-1',
				desiredGeneration: 7,
				snapshots: [SNAPSHOT],
				onRefreshSnapshots
			}
		});

		await confirmRestore();

		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1);
	});

	it('does not reload snapshots when mutations are rejected', async () => {
		vi.mocked(deleteSnapshot).mockRejectedValue(
			new BFFError('snapshot deletion refused', 409, 'CONFLICT')
		);
		const onRefreshSnapshots = vi.fn();
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await confirmDelete();
		await waitFor(() =>
			expect(toast.toasts.some((entry) => entry.type === 'error')).toBe(true)
		);
		expect(onRefreshSnapshots).not.toHaveBeenCalled();
		expect(screen.queryByTestId('operation-outcome')).toBeNull();

		cleanup();
		vi.mocked(restoreSnapshot).mockRejectedValue(
			new BFFError('snapshot restore conflicts with the current VM generation', 409, 'CONFLICT')
		);
		render(VmSnapshots, {
			props: {
				vmId: 'vm-1',
				desiredGeneration: 7,
				snapshots: [SNAPSHOT],
				onRefreshSnapshots
			}
		});
		await confirmRestore();
		await screen.findByTestId('snapshot-restore-error');
		expect(onRefreshSnapshots).not.toHaveBeenCalled();
	});
});
