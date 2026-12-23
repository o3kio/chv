import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: () => 'token-123'
}));
vi.mock('#lib/bff/vms.ts', () => ({
	updateVmMetadata: vi.fn()
}));
vi.mock('#lib/stores/mutation.svelte.ts', async () => {
	const actual = await vi.importActual<typeof import('#lib/stores/mutation.svelte.ts')>(
		'#lib/stores/mutation.svelte.ts'
	);
	return {
		...actual,
		mutateWithRefresh: vi.fn()
	};
});

import { updateVmMetadata } from '#lib/bff/vms.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import VmMetadataEditDialog from './VmMetadataEditDialog.svelte';

describe('VmMetadataEditDialog', () => {
	beforeEach(() => {
		vi.mocked(updateVmMetadata).mockReset();
		vi.mocked(mutateWithRefresh).mockReset();
	});

	afterEach(() => cleanup());

	it('validates locally, submits changed metadata with expected_generation, and closes', async () => {
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true } as never;
		});
		vi.mocked(updateVmMetadata).mockResolvedValue({
			accepted: true,
			task_id: 'task-1',
			vm_id: 'vm-1',
			summary: 'Updating VM metadata'
		});

		render(VmMetadataEditDialog, {
			props: {
				open: true,
				vmId: 'vm-1',
				vmName: 'web-server',
				description: 'Old note',
				labels: { env: 'prod' },
				desiredGeneration: 7
			}
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		expect(screen.getByTestId('metadata-edit-error').textContent).toBe(
			'No metadata changes to save.'
		);
		expect(updateVmMetadata).not.toHaveBeenCalled();

		await fireEvent.input(screen.getByLabelText('Description'), { target: { value: 'New note' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Add label' }));
		await fireEvent.input(screen.getByLabelText('Label key 2'), { target: { value: 'bad key' } });
		await fireEvent.input(screen.getByLabelText('Label value 2'), { target: { value: 'x' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		expect(screen.getByTestId('metadata-edit-error').textContent).toContain('Label key');
		expect(updateVmMetadata).not.toHaveBeenCalled();

		await fireEvent.input(screen.getByLabelText('Label key 2'), { target: { value: 'tier' } });
		await fireEvent.input(screen.getByLabelText('Label value 2'), { target: { value: 'web' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await waitFor(() => expect(updateVmMetadata).toHaveBeenCalledTimes(1));
		expect(vi.mocked(updateVmMetadata).mock.calls[0]?.[0]).toEqual({
			vm_id: 'vm-1',
			description: 'New note',
			labels: { env: 'prod', tier: 'web' },
			expected_generation: 7
		});
		const opts = vi.mocked(mutateWithRefresh).mock.calls[0]?.[1];
		expect(opts).toMatchObject({
			patterns: ['vms:'],
			detailId: 'vm-1',
			throwOnRefreshFailure: true,
			operation: {
				action: 'UpdateVmMetadata',
				targetKind: 'vm',
				targetId: 'vm-1'
			}
		});
	});

	it('keeps the dialog open and shows a server rejection inline', async () => {
		vi.mocked(mutateWithRefresh).mockRejectedValue(
			Object.assign(new Error('stale generation for vm vm-1'), {
				outcomePhase: 'rejected'
			})
		);

		render(VmMetadataEditDialog, {
			props: {
				open: true,
				vmId: 'vm-1',
				vmName: 'web-server',
				description: null,
				labels: {},
				desiredGeneration: 7
			}
		});
		await fireEvent.input(screen.getByLabelText('Description'), { target: { value: 'Changed' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await waitFor(() =>
			expect(screen.getByTestId('metadata-edit-error').textContent).toContain('stale generation')
		);
		expect(screen.getByRole('dialog', { name: 'Edit metadata' })).toBeTruthy();
	});
});
