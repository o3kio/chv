import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import ImportImageModal from './ImportImageModal.svelte';
import { importImage, uploadImage } from '#lib/bff/images.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { BFFError } from '#lib/bff/client.ts';

vi.mock('#lib/bff/images.ts', () => ({
	uploadImage: vi.fn(),
	importImage: vi.fn(),
	deleteImage: vi.fn()
}));
vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator())
}));

const NODES = [
	{
		node_id: 'node-1',
		name: 'hv-01',
		cluster: 'c1',
		state: 'TenantReady',
		health: 'healthy',
		schedulable: true,
		cpu: '0/8',
		memory: '0/32 GiB',
		storage: '0/100 GiB',
		network: 'ok',
		version: '0.4.0',
		maintenance: false,
		active_tasks: 0,
		alerts: 0
	},
	{
		node_id: 'node-2',
		name: 'hv-02',
		cluster: 'c1',
		state: 'TenantReady',
		health: 'healthy',
		schedulable: true,
		cpu: '0/8',
		memory: '0/32 GiB',
		storage: '0/100 GiB',
		network: 'ok',
		version: '0.4.0',
		maintenance: false,
		active_tasks: 0,
		alerts: 0
	}
];

function nodesResponse(items = NODES) {
	return {
		items,
		page: { page: 1, page_size: 200, total_items: items.length },
		filters: { applied: {} }
	};
}

const UPLOAD_RESULT = {
	image_id: 'img-new',
	name: 'ubuntu',
	node_id: 'node-1',
	format: 'qcow2',
	size_bytes: 12,
	checksum: 'sha256:' + 'b'.repeat(64),
	source_url: '/var/lib/chv/stord/images/img-new.qcow2',
	status: 'available'
};

function selectFile(file: File) {
	const input = document.querySelector('input[type="file"]') as HTMLInputElement;
	Object.defineProperty(input, 'files', { value: [file], configurable: true });
	return fireEvent.change(input);
}

async function waitForNodeOptions() {
	await waitFor(() => {
		const select = document.querySelector('#upload-image-node') as HTMLSelectElement | null;
		expect(select).toBeTruthy();
		expect(select!.options.length).toBeGreaterThan(1);
		expect(select!.disabled).toBe(false);
	});
}

async function chooseNode(value: string) {
	const select = document.querySelector('#upload-image-node') as HTMLSelectElement;
	await fireEvent.change(select, { target: { value } });
	await tick();
}

describe('ImportImageModal (#1208)', () => {
	beforeEach(() => {
		vi.mocked(listNodes).mockReset().mockResolvedValue(nodesResponse());
		vi.mocked(uploadImage).mockReset().mockResolvedValue(UPLOAD_RESULT);
		vi.mocked(importImage).mockReset().mockResolvedValue({
			image_id: 'img-meta',
			name: 'remote',
			source_url: 'https://example.invalid/img.qcow2',
			format: 'qcow2',
			status: 'available'
		});
		vi.mocked(mutateWithRefresh)
			.mockReset()
			.mockImplementation(async (mutator: () => Promise<unknown>) => mutator());
	});

	afterEach(() => {
		cleanup();
	});

	it('defaults to real qcow2 upload and labels JSON import as advanced/admin metadata registration', async () => {
		render(ImportImageModal, { props: { open: true } });
		await waitFor(() => expect(listNodes).toHaveBeenCalled());
		// The palette command and /images button both say "Import image"; keep
		// the dialog's accessible name aligned with those operators' entry points.
		expect(screen.getByRole('dialog', { name: 'Import image' })).toBeTruthy();
		expect(screen.getByRole('tab', { name: 'Upload qcow2' }).getAttribute('aria-selected')).toBe(
			'true'
		);
		expect(screen.getByRole('tab', { name: 'Advanced / admin registration' })).toBeTruthy();
		expect(screen.getByLabelText(/Target node/)).toBeTruthy();
		expect(screen.getByText(/does not upload or verify bytes|streamed through the control plane/i)).toBeTruthy();
		await fireEvent.click(screen.getByRole('tab', { name: 'Advanced / admin registration' }));
		expect(screen.getByText(/stores metadata only; it does not upload or verify bytes/i)).toBeTruthy();
	});

	it('requires node selection when multiple nodes exist and preselects the only node', async () => {
		vi.mocked(listNodes).mockResolvedValueOnce(nodesResponse([NODES[0]]));
		const { unmount } = render(ImportImageModal, { props: { open: true } });
		await waitFor(() => {
			const select = document.querySelector('#upload-image-node') as HTMLSelectElement;
			expect(select.value).toBe('node-1');
		});
		unmount();

		render(ImportImageModal, { props: { open: true } });
		await waitFor(() => {
			const select = document.querySelector('#upload-image-node') as HTMLSelectElement;
			expect(select.value).toBe('');
			expect(clearOptions(select)).toEqual(['', 'node-1', 'node-2']);
		});
	});

	it('streams the selected file with verified metadata and closes on success', async () => {
		const onSuccess = vi.fn();
		render(ImportImageModal, { props: { open: true, onSuccess } });
		await waitForNodeOptions();

		await chooseNode('node-1');
		const file = new File(['QFI\u00fb1234'], 'ubuntu.qcow2');
		await selectFile(file);
		await fireEvent.input(document.querySelector('input[placeholder="ubuntu-22.04"]')!, {
			target: { value: 'ubuntu' }
		});
		await fireEvent.input(document.querySelector('input[placeholder^="sha256:"]')!, {
			target: { value: 'sha256:' + 'c'.repeat(64) }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Upload image' }));

		await waitFor(() => expect(uploadImage).toHaveBeenCalled());
		expect(uploadImage).toHaveBeenCalledWith(
			expect.objectContaining({
				file,
				name: 'ubuntu',
				node_id: 'node-1',
				expected_size_bytes: file.size,
				expected_sha256: 'sha256:' + 'c'.repeat(64),
				os: 'linux',
				architecture: 'x86_64',
				format: 'qcow2',
				idempotency_key: expect.stringMatching(/^upload-[A-Za-z0-9._-]{1,120}$/)
			}),
			'test-token',
			expect.objectContaining({
				signal: expect.any(AbortSignal),
				onProgress: expect.any(Function)
			})
		);
		expect(importImage).not.toHaveBeenCalled();
		await waitFor(() => expect(onSuccess).toHaveBeenCalled());
	});

	it('surfaces server refusal truthfully and keeps the dialog open', async () => {
		const onSuccess = vi.fn();
		vi.mocked(uploadImage).mockRejectedValueOnce(
			new BFFError('image upload would exceed the cluster image storage budget', 507, 'INSUFFICIENT_STORAGE')
		);
		render(ImportImageModal, { props: { open: true, onSuccess } });
		await waitForNodeOptions();
		await chooseNode('node-1');
		await selectFile(new File(['abc'], 'disk.qcow2'));
		await fireEvent.input(document.querySelector('input[placeholder="ubuntu-22.04"]')!, {
			target: { value: 'disk' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Upload image' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('INSUFFICIENT_STORAGE');
		expect(alert.textContent).toContain('cluster image storage budget');
		expect(onSuccess).not.toHaveBeenCalled();
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('reuses the same upload idempotency key when retrying an unchanged form', async () => {
		vi.mocked(uploadImage)
			.mockRejectedValueOnce(new BFFError('temporary failure', 503, 'NODE_UNAVAILABLE'))
			.mockResolvedValueOnce({ ...UPLOAD_RESULT, replayed: true });
		render(ImportImageModal, { props: { open: true } });
		await waitForNodeOptions();
		await chooseNode('node-2');
		await selectFile(new File(['abc'], 'disk.qcow2'));
		await fireEvent.input(document.querySelector('input[placeholder="ubuntu-22.04"]')!, {
			target: { value: 'retry-img' }
		});
		const button = () => screen.getByRole('button', { name: 'Upload image' });
		await fireEvent.click(button());
		await waitFor(() => expect(uploadImage).toHaveBeenCalledTimes(1));
		await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('NODE_UNAVAILABLE'));
		await fireEvent.click(button());
		await waitFor(() => expect(uploadImage).toHaveBeenCalledTimes(2));
		const firstKey = vi.mocked(uploadImage).mock.calls[0][0].idempotency_key;
		const secondKey = vi.mocked(uploadImage).mock.calls[1][0].idempotency_key;
		expect(firstKey).toMatch(/^upload-[A-Za-z0-9._-]+$/);
		expect(secondKey).toBe(firstKey);
	});

	it('aborts the in-flight upload when Cancel upload is clicked', async () => {
		let seenSignal: AbortSignal | undefined;
		let rejectUpload!: (error: unknown) => void;
		vi.mocked(uploadImage).mockImplementationOnce(
			(_input, _token, options) =>
				new Promise((_resolve, reject) => {
					seenSignal = options?.signal;
					rejectUpload = reject;
					options?.signal?.addEventListener('abort', () => {
						reject(new BFFError('Upload cancelled', 408, 'UPLOAD_CANCELLED'));
					});
				})
		);
		render(ImportImageModal, { props: { open: true } });
		await waitForNodeOptions();
		await chooseNode('node-1');
		await selectFile(new File(['abc'], 'disk.qcow2'));
		await fireEvent.input(document.querySelector('input[placeholder="ubuntu-22.04"]')!, {
			target: { value: 'disk' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Upload image' }));

		await waitFor(() => expect(screen.getByRole('button', { name: 'Cancel upload' })).toBeTruthy());
		expect((screen.getByRole('button', { name: 'Close modal' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		await fireEvent.click(screen.getByRole('button', { name: 'Cancel upload' }));
		await waitFor(() => expect(seenSignal?.aborted).toBe(true));
		await waitFor(() =>
			expect(screen.getByRole('alert').textContent).toContain('UPLOAD_CANCELLED')
		);
		expect(rejectUpload).toBeTypeOf('function');
	});

	it('keeps JSON metadata import for remote/admin registration', async () => {
		const onSuccess = vi.fn();
		render(ImportImageModal, { props: { open: true, onSuccess } });
		await waitFor(() => expect(listNodes).toHaveBeenCalled());
		await fireEvent.click(screen.getByRole('tab', { name: 'Advanced / admin registration' }));
		await fireEvent.input(document.querySelector('input[placeholder="ubuntu-22.04"]')!, {
			target: { value: 'remote-img' }
		});
		await fireEvent.input(
			document.querySelector('input[placeholder^="https://"]')!,
			{ target: { value: 'https://example.invalid/img.qcow2' } }
		);
		await fireEvent.click(screen.getByRole('button', { name: 'Register metadata' }));

		await waitFor(() => expect(importImage).toHaveBeenCalled());
		expect(importImage).toHaveBeenCalledWith(
			{
				name: 'remote-img',
				source_url: 'https://example.invalid/img.qcow2',
				checksum: undefined,
				os: 'linux',
				architecture: 'x86_64',
				format: 'qcow2'
			},
			'test-token'
		);
		expect(uploadImage).not.toHaveBeenCalled();
		await waitFor(() => expect(onSuccess).toHaveBeenCalled());
	});
});

function clearOptions(select: HTMLSelectElement): string[] {
	return Array.from(select.options).map((option) => option.value);
}
