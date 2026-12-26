import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

vi.mock('#lib/bff/volumes.ts', () => ({
	createVolume: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator())
}));

import { listNodes } from '#lib/bff/nodes.ts';
import { createVolume } from '#lib/bff/volumes.ts';
import CreateVolumeModal from './CreateVolumeModal.svelte';

function byId<T extends HTMLElement = HTMLInputElement>(id: string): T {
	const element = document.getElementById(id);
	if (!element) throw new Error(`#${id} is not rendered`);
	return element as T;
}

async function setValue(id: string, value: string) {
	await fireEvent.input(byId(id), { target: { value } });
}

async function renderOpenForm() {
	vi.mocked(listNodes).mockResolvedValue({ items: [] } as never);
	render(CreateVolumeModal, { props: { open: true } });
	await waitFor(() => expect(byId('volume-node')).toBeTruthy());
	await setValue('volume-name', 'qos-volume');
	await setValue('volume-node', 'node-1');
}

describe('CreateVolumeModal disk QoS fields (#1258)', () => {
	beforeEach(() => {
		vi.mocked(listNodes).mockReset();
		vi.mocked(createVolume)
			.mockReset()
			.mockResolvedValue({
				accepted: true,
				task_id: 'task-create-1',
				volume_id: 'vol-qos',
				summary: 'Creating volume qos-volume',
				next_refresh_path: '/api/v1/tasks/task-create-1'
			});
	});

	afterEach(() => cleanup());

	it('types, clears, and submits QoS values without crashing', async () => {
		await renderOpenForm();

		const bytes = byId('volume-create-qos-bytes');
		const iops = byId('volume-create-qos-iops');
		const bytesBurst = byId('volume-create-qos-bytes-burst');
		const iopsBurst = byId('volume-create-qos-iops-burst');
		expect(bytes.type).toBe('text');
		expect(bytes.getAttribute('inputmode')).toBe('numeric');

		await setValue('volume-create-qos-bytes', '1048576');
		await setValue('volume-create-qos-iops', '500');
		await setValue('volume-create-qos-bytes-burst', '2097152');
		await setValue('volume-create-qos-iops-burst', '100');
		expect(bytes.value).toBe('1048576');
		expect(iops.value).toBe('500');

		// Clearing a populated field must produce the string '' and remain valid.
		await setValue('volume-create-qos-bytes-burst', '');
		await setValue('volume-create-qos-iops-burst', '');
		expect(bytesBurst.value).toBe('');
		expect(iopsBurst.value).toBe('');

		await fireEvent.click(screen.getByRole('button', { name: 'Create volume' }));

		await waitFor(() => expect(createVolume).toHaveBeenCalledTimes(1));
		expect(vi.mocked(createVolume).mock.calls[0]).toEqual([
			{
				name: 'qos-volume',
				node_id: 'node-1',
				capacity_bytes: 10 * 1024 ** 3,
				qos: {
					max_bytes_per_sec: 1_048_576,
					max_iops: 500
				}
			},
			'test-token'
		]);
	});

	it('clears every QoS field and omits qos from the create payload', async () => {
		await renderOpenForm();

		await setValue('volume-create-qos-bytes', '1048576');
		await setValue('volume-create-qos-iops', '500');
		await setValue('volume-create-qos-bytes', '');
		await setValue('volume-create-qos-iops', '');
		expect(byId('volume-create-qos-bytes').value).toBe('');
		expect(byId('volume-create-qos-iops').value).toBe('');

		await fireEvent.click(screen.getByRole('button', { name: 'Create volume' }));

		await waitFor(() => expect(createVolume).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createVolume).mock.calls[0][0];
		expect(payload).toEqual({
			name: 'qos-volume',
			node_id: 'node-1',
			capacity_bytes: 10 * 1024 ** 3
		});
		expect('qos' in payload).toBe(false);
	});
});
