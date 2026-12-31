import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import LocalImageUpload from './LocalImageUpload.svelte';
import { uploadImage } from '#lib/bff/images.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { BFFError } from '#lib/bff/client.ts';

vi.mock('#lib/bff/images.ts', () => ({
	uploadImage: vi.fn()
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
	name: 'disk-image',
	node_id: 'node-1',
	format: 'qcow2',
	size_bytes: 3,
	checksum: 'sha256:' + 'b'.repeat(64),
	source_url: '/var/lib/chv/stord/images/img-new.qcow2',
	status: 'available'
};

const INITIAL_LAST_MODIFIED = 1_700_000_000_000;
const INITIAL_CHECKSUM = 'sha256:' + 'a'.repeat(64);
const MAX_UPLOAD_BYTES = 100 * 1024 * 1024 * 1024;

async function selectFile(file: File): Promise<void> {
	const input = document.querySelector('input[type="file"]') as HTMLInputElement;
	Object.defineProperty(input, 'files', { value: [file], configurable: true });
	await fireEvent.change(input);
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

async function setInput(selector: string, value: string) {
	const input = document.querySelector(selector) as HTMLInputElement;
	await fireEvent.input(input, { target: { value } });
}

function setName(value: string) {
	return setInput('input[placeholder="ubuntu-22.04"]', value);
}

function setChecksum(value: string) {
	return setInput('input[placeholder^="sha256:"]', value);
}

async function chooseArchitecture(value: string) {
	const select = document.querySelectorAll('select')[2] as HTMLSelectElement;
	await fireEvent.change(select, { target: { value } });
	await tick();
}

async function chooseOsFamily(value: string) {
	const select = document.querySelectorAll('select')[1] as HTMLSelectElement;
	// The upload form currently offers only Linux. Add a temporary option so the
	// test can prove OS family is part of the retry signature too.
	const option = document.createElement('option');
	option.value = value;
	option.textContent = value;
	select.appendChild(option);
	await fireEvent.change(select, { target: { value } });
	await tick();
}

function clearOptions(select: HTMLSelectElement): string[] {
	return Array.from(select.options).map((option) => option.value);
}

function initialUploadFile() {
	return new File(['abc'], 'disk.qcow2', { lastModified: INITIAL_LAST_MODIFIED });
}

describe('LocalImageUpload (#1208)', () => {
	beforeEach(() => {
		vi.mocked(listNodes).mockReset().mockResolvedValue(nodesResponse());
		vi.mocked(uploadImage).mockReset().mockResolvedValue(UPLOAD_RESULT);
		vi.mocked(mutateWithRefresh)
			.mockReset()
			.mockImplementation(async (mutator: () => Promise<unknown>) => mutator());
	});

	afterEach(() => {
		cleanup();
	});

	it('reports node-load failures and keeps upload disabled', async () => {
		vi.mocked(listNodes).mockRejectedValueOnce(new Error('node catalog offline'));
		render(LocalImageUpload);

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('Could not load nodes: node catalog offline');
		const select = document.querySelector('#upload-image-node') as HTMLSelectElement;
		expect(select.disabled).toBe(true);
		expect(Array.from(select.options).map((option) => option.textContent?.trim())).toEqual([
			'No available nodes'
		]);
		expect((screen.getByRole('button', { name: 'Upload image' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		expect(uploadImage).not.toHaveBeenCalled();
	});

	it('filters removed nodes and preselects the only eligible node', async () => {
		vi.mocked(listNodes).mockResolvedValueOnce(
			nodesResponse([
				NODES[0],
				{ ...NODES[1], node_id: 'node-removed', name: 'hv-removed', state: 'NodeRemoved' },
				{ ...NODES[1], node_id: 'node-gone', name: 'hv-gone', state: 'removed' }
			])
		);
		render(LocalImageUpload);

		await waitForNodeOptions();
		const select = document.querySelector('#upload-image-node') as HTMLSelectElement;
		expect(clearOptions(select)).toEqual(['', 'node-1']);
		expect(select.value).toBe('node-1');
		expect((screen.getByRole('button', { name: 'Upload image' }) as HTMLButtonElement).disabled).toBe(
			false
		);
	});

	it('disables upload when every node is removed', async () => {
		vi.mocked(listNodes).mockResolvedValueOnce(
			nodesResponse([{ ...NODES[0], state: 'NodeRemoved' }])
		);
		render(LocalImageUpload);

		const select = document.querySelector('#upload-image-node') as HTMLSelectElement;
		await waitFor(() => expect(select.options[0]?.textContent?.trim()).toBe('No available nodes'));
		expect(clearOptions(select)).toEqual(['']);
		expect(select.disabled).toBe(true);
		expect((screen.getByRole('button', { name: 'Upload image' }) as HTMLButtonElement).disabled).toBe(
			true
		);
	});

	const VALIDATION_CASES: Array<{
		name: string;
		prepare: () => Promise<void>;
		message: string;
	}> = [
		{
			name: 'an empty name',
			prepare: async () => {
				await chooseNode('node-1');
				await selectFile(initialUploadFile());
				await setName('   ');
			},
			message: 'Name is required'
		},
		{
			name: 'an invalid name',
			prepare: async () => {
				await chooseNode('node-1');
				await selectFile(initialUploadFile());
				await setName('bad/name');
			},
			message: 'Name must be 1-64 characters using letters, digits, spaces, dot, underscore, or dash'
		},
		{
			name: 'a name over 64 characters',
			prepare: async () => {
				await chooseNode('node-1');
				await selectFile(initialUploadFile());
				await setName('a'.repeat(65));
			},
			message: 'Name must be 1-64 characters using letters, digits, spaces, dot, underscore, or dash'
		},
		{
			name: 'a missing node',
			prepare: async () => {
				await selectFile(initialUploadFile());
				await setName('disk-image');
			},
			message: 'Select the target node that will receive the image'
		},
		{
			name: 'a missing file',
			prepare: async () => {
				await chooseNode('node-1');
				await setName('disk-image');
			},
			message: 'Select a qcow2 file to upload'
		},
		{
			name: 'a zero-size file',
			prepare: async () => {
				await chooseNode('node-1');
				await selectFile(new File([], 'empty.qcow2'));
				await setName('disk-image');
			},
			message: 'The selected file is empty'
		},
		{
			name: 'a file over 100 GiB',
			prepare: async () => {
				await chooseNode('node-1');
				const file = initialUploadFile();
				Object.defineProperty(file, 'size', {
					value: MAX_UPLOAD_BYTES + 1,
					configurable: true
				});
				await selectFile(file);
				await setName('disk-image');
			},
			message: 'The selected file exceeds the 100 GiB per-request upload cap'
		},
		{
			name: 'a malformed SHA-256 checksum',
			prepare: async () => {
				await chooseNode('node-1');
				await selectFile(initialUploadFile());
				await setName('disk-image');
				await setChecksum('sha256:' + 'g'.repeat(64));
			},
			message: 'Expected SHA-256 must be 64 hex characters, optionally prefixed with sha256:'
		}
	];

	it.each(VALIDATION_CASES)('rejects $name without calling uploadImage', async ({ prepare, message }) => {
		render(LocalImageUpload);
		await waitForNodeOptions();
		await prepare();

		await fireEvent.click(screen.getByRole('button', { name: 'Upload image' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain(message);
		expect(uploadImage).not.toHaveBeenCalled();
	});

	const ROTATION_CASES: Array<{
		name: string;
		mutate: () => Promise<void>;
		assertChangedRequest: (input: Parameters<typeof uploadImage>[0]) => void;
	}> = [
		{
			name: 'file name',
			mutate: () =>
				selectFile(new File(['abc'], 'renamed.qcow2', { lastModified: INITIAL_LAST_MODIFIED })),
			assertChangedRequest: (input) => expect(input.file.name).toBe('renamed.qcow2')
		},
		{
			name: 'file size',
			mutate: () =>
				selectFile(new File(['abcdef'], 'disk.qcow2', { lastModified: INITIAL_LAST_MODIFIED })),
			assertChangedRequest: (input) => expect(input.file.size).toBe(6)
		},
		{
			name: 'file last-modified time',
			mutate: () =>
				selectFile(
					new File(['abc'], 'disk.qcow2', { lastModified: INITIAL_LAST_MODIFIED + 1_000 })
				),
			assertChangedRequest: (input) =>
				expect(input.file.lastModified).toBe(INITIAL_LAST_MODIFIED + 1_000)
		},
		{
			name: 'image name',
			mutate: () => setName('renamed-image'),
			assertChangedRequest: (input) => expect(input.name).toBe('renamed-image')
		},
		{
			name: 'target node',
			mutate: () => chooseNode('node-2'),
			assertChangedRequest: (input) => expect(input.node_id).toBe('node-2')
		},
		{
			name: 'OS family',
			mutate: () => chooseOsFamily('windows'),
			assertChangedRequest: (input) => expect(input.os).toBe('windows')
		},
		{
			name: 'architecture',
			mutate: () => chooseArchitecture('aarch64'),
			assertChangedRequest: (input) => expect(input.architecture).toBe('aarch64')
		},
		{
			name: 'checksum',
			mutate: () => setChecksum('sha256:' + 'b'.repeat(64)),
			assertChangedRequest: (input) => expect(input.expected_sha256).toBe('sha256:' + 'b'.repeat(64))
		}
	];

	it.each(ROTATION_CASES)(
		'rotates the idempotency key after a failed upload when $name changes',
		async ({ mutate, assertChangedRequest }) => {
			vi.mocked(uploadImage)
				.mockRejectedValueOnce(new BFFError('temporary failure', 503, 'NODE_UNAVAILABLE'))
				.mockResolvedValueOnce(UPLOAD_RESULT);
			render(LocalImageUpload);
			await waitForNodeOptions();
			await chooseNode('node-1');
			await selectFile(initialUploadFile());
			await setName('disk-image');
			await setChecksum(INITIAL_CHECKSUM);

			const button = () => screen.getByRole('button', { name: 'Upload image' });
			await fireEvent.click(button());
			await waitFor(() => expect(uploadImage).toHaveBeenCalledTimes(1));
			await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('NODE_UNAVAILABLE'));

			await mutate();
			await fireEvent.click(button());
			await waitFor(() => expect(uploadImage).toHaveBeenCalledTimes(2));

			const first = vi.mocked(uploadImage).mock.calls[0][0];
			const second = vi.mocked(uploadImage).mock.calls[1][0];
			expect(first.idempotency_key).toMatch(/^upload-[A-Za-z0-9._-]+$/);
			expect(second.idempotency_key).toMatch(/^upload-[A-Za-z0-9._-]+$/);
			expect(second.idempotency_key).not.toBe(first.idempotency_key);
			assertChangedRequest(second);
		}
	);

	it('updates the progress display from upload progress callbacks', async () => {
		let resolveUpload!: (value: typeof UPLOAD_RESULT) => void;
		let reportProgress:
			| ((progress: { loaded: number; total: number; percent: number }) => void)
			| undefined;
		vi.mocked(uploadImage).mockImplementationOnce(
			(_input, _token, options) =>
				new Promise((resolve) => {
					reportProgress = options?.onProgress;
					resolveUpload = resolve;
				})
		);
		const onSuccess = vi.fn();
		render(LocalImageUpload, { props: { onSuccess } });
		await waitForNodeOptions();
		await chooseNode('node-1');
		await selectFile(initialUploadFile());
		await setName('disk-image');
		await fireEvent.click(screen.getByRole('button', { name: 'Upload image' }));

		await waitFor(() => expect(reportProgress).toBeTypeOf('function'));
		expect(screen.getByRole('status').textContent).toContain('Uploading 0%');
		expect((document.querySelector('progress') as HTMLProgressElement).value).toBe(0);

		reportProgress!({ loaded: 1, total: 3, percent: 33 });
		await tick();
		expect(screen.getByRole('status').textContent).toContain('Uploading 33%');
		expect((document.querySelector('progress') as HTMLProgressElement).value).toBe(33);

		reportProgress!({ loaded: 3, total: 3, percent: 100 });
		await tick();
		expect(screen.getByRole('status').textContent).toContain('Uploading 100%');
		expect((document.querySelector('progress') as HTMLProgressElement).value).toBe(100);

		resolveUpload(UPLOAD_RESULT);
		await waitFor(() => expect(onSuccess).toHaveBeenCalled());
		expect(screen.queryByRole('status')).toBeNull();
	});
});
