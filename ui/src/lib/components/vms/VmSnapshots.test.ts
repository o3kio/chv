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

import { deleteSnapshot } from '#lib/bff/snapshots.ts';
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

	it('shows an ambiguous notice and does not report success when delete has no operation reference', async () => {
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
		expect(notice.textContent).toContain('no operation reference was returned');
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
