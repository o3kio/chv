import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/volumes.ts', () => ({
	createVolume: vi.fn(),
	deleteVolume: vi.fn(),
	getVolume: vi.fn(),
	mutateVolume: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator()),
	isMutationOutcomeError: vi.fn(() => false)
}));

import { createVolume, mutateVolume } from '#lib/bff/volumes.ts';
import VmAddDiskDialog from './VmAddDiskDialog.svelte';

describe('VmAddDiskDialog disk QoS fields (#1258)', () => {
	beforeEach(() => {
		vi.mocked(createVolume).mockReset().mockResolvedValue({
			accepted: true,
			task_id: 'task-create-1',
			volume_id: 'vol-new',
			summary: 'Creating volume data-disk',
			next_refresh_path: '/api/v1/tasks/task-create-1'
		});
		vi.mocked(mutateVolume).mockReset().mockResolvedValue({
			accepted: true,
			task_id: 'task-attach-1',
			volume_id: 'vol-new',
			summary: 'Attaching volume vol-new'
		});
	});

	afterEach(() => cleanup());

	it('types, clears, and submits QoS values through the add-disk form', async () => {
		render(VmAddDiskDialog, {
			props: { open: true, vmId: 'vm-1', vmName: 'web-server', nodeId: 'node-1' }
		});

		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		const bytes = within(dialog).getByLabelText('Max bandwidth (bytes/s)') as HTMLInputElement;
		const iops = within(dialog).getByLabelText('Max IOPS') as HTMLInputElement;
		const bytesBurst = within(dialog).getByLabelText(
			'Bandwidth burst (bytes)'
		) as HTMLInputElement;
		expect(bytes.type).toBe('text');
		expect(bytes.getAttribute('inputmode')).toBe('numeric');

		await fireEvent.input(bytes, { target: { value: '1048576' } });
		await fireEvent.input(iops, { target: { value: '500' } });
		await fireEvent.input(bytesBurst, { target: { value: '4096' } });
		expect(bytesBurst.value).toBe('4096');
		await fireEvent.input(bytesBurst, { target: { value: '' } });
		expect(bytesBurst.value).toBe('');

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		await waitFor(() => expect(createVolume).toHaveBeenCalledTimes(1));
		expect(vi.mocked(createVolume).mock.calls[0]).toEqual([
			{
				name: 'web-server-disk',
				node_id: 'node-1',
				capacity_bytes: 10 * 1024 ** 3,
				qos: {
					max_bytes_per_sec: 1_048_576,
					max_iops: 500
				}
			},
			'test-token'
		]);
		await waitFor(() =>
			expect(mutateVolume).toHaveBeenCalledWith(
				{
					volume_id: 'vol-new',
					action: 'attach',
					force: false,
					vm_id: 'vm-1'
				},
				'test-token'
			)
		);
	});

	it('clears every QoS field and omits qos from the create payload', async () => {
		render(VmAddDiskDialog, {
			props: { open: true, vmId: 'vm-1', vmName: 'web-server', nodeId: 'node-1' }
		});

		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		for (const label of [
			'Max bandwidth (bytes/s)',
			'Max IOPS',
			'Bandwidth burst (bytes)',
			'IOPS burst'
		]) {
			const input = within(dialog).getByLabelText(label) as HTMLInputElement;
			await fireEvent.input(input, { target: { value: '12' } });
			await fireEvent.input(input, { target: { value: '' } });
			expect(input.value).toBe('');
		}

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		await waitFor(() => expect(createVolume).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createVolume).mock.calls[0][0];
		expect(payload).toEqual({
			name: 'web-server-disk',
			node_id: 'node-1',
			capacity_bytes: 10 * 1024 ** 3
		});
		expect('qos' in payload).toBe(false);
	});
});
