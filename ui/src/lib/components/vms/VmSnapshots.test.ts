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
	created_at: '2026-12-11T00:00:00Z',
	size_bytes: 1024,
	status: 'ready'
};

describe('VmSnapshots delete outcomes', () => {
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

	it('shows an ambiguous notice and does not report success when delete has no task reference', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			task_id: null,
			snapshot_id: 'snap-1',
			summary: 'Snapshot snap-1 deleted'
		} as any);
		render(VmSnapshots, { props: { vmId: 'vm-1', snapshots: [SNAPSHOT] } });

		await confirmDelete();

		const notice = await screen.findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('ambiguous');
		expect(notice.textContent).toContain('Delete snapshot accepted for vm-1/snap-1');
		expect(notice.textContent).toContain('no task reference was returned');
		expect(notice.textContent?.toLowerCase()).not.toContain('deleted');
		await waitFor(() => expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1));
		expect(toast.toasts.some((entry) => entry.type === 'success')).toBe(false);
		expect(operationOutcomes.byKey('request:1')).toMatchObject({
			phase: 'ambiguous',
			operationId: null
		});
	});

	it('keeps accepted-with-reference deletes in the accepted-running path', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-delete-1',
			snapshot_id: 'snap-1',
			summary: 'Deleting snapshot snap-1'
		} as any);
		render(VmSnapshots, { props: { vmId: 'vm-1', snapshots: [SNAPSHOT] } });

		await confirmDelete();

		await waitFor(() =>
			expect(operationOutcomes.byOperationId('task-delete-1')?.phase).toBe('accepted-running')
		);
		expect(screen.queryByTestId('operation-outcome')).toBeNull();
		expect(toast.toasts.some((entry) => entry.type === 'info')).toBe(true);
		expect(toast.toasts.some((entry) => entry.type === 'success')).toBe(false);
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
			vm_id: 'vm-1',
			summary: 'Restoring snapshot snap-1'
		} as any);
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
			summary: 'Creating snapshot'
		} as any);
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await submitCreate();

		await waitFor(() =>
			expect(createSnapshot).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', name: 'pre-upgrade' },
				'test-token'
			)
		);
		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('reloads snapshots after delete is accepted with an operation reference', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-delete-1',
			snapshot_id: 'snap-1',
			summary: 'Deleting snapshot snap-1'
		} as any);
		const onRefreshSnapshots = vi.fn().mockResolvedValue(undefined);
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await confirmDelete();

		await waitFor(() => expect(onRefreshSnapshots).toHaveBeenCalledTimes(1));
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(1);
	});

	it('reloads snapshots after restore succeeds', async () => {
		vi.mocked(restoreSnapshot).mockResolvedValue({
			accepted: true,
			task_id: 'task-restore-1',
			vm_id: 'vm-1',
			summary: 'Restoring snapshot snap-1'
		} as any);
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

	it('does not reload snapshots when a mutation is ambiguous or rejected', async () => {
		vi.mocked(deleteSnapshot).mockResolvedValue({
			accepted: true,
			task_id: null,
			snapshot_id: 'snap-1',
			summary: 'Snapshot snap-1 deleted'
		} as any);
		const onRefreshSnapshots = vi.fn();
		render(VmSnapshots, {
			props: { vmId: 'vm-1', snapshots: [SNAPSHOT], onRefreshSnapshots }
		});

		await confirmDelete();
		await screen.findByTestId('operation-outcome');
		expect(onRefreshSnapshots).not.toHaveBeenCalled();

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
