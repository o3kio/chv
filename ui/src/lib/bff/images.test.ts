import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BFFError, bffUpload } from './client';
import { deleteImage, uploadImage } from './images';

type ProgressHandler = ((event: ProgressEvent) => void) | null;

class FakeXMLHttpRequest {
	static last: FakeXMLHttpRequest | null = null;
	method = '';
	url = '';
	async = true;
	withCredentials = false;
	status = 0;
	responseText = '';
	headers: Record<string, string> = {};
	responseHeaders: Record<string, string> = {};
	body: unknown;
	upload: { onprogress: ProgressHandler } = { onprogress: null };
	onload: (() => void) | null = null;
	onerror: (() => void) | null = null;
	onabort: (() => void) | null = null;
	aborted = false;

	constructor() {
		FakeXMLHttpRequest.last = this;
	}

	open(method: string, url: string) {
		this.method = method;
		this.url = url;
	}

	setRequestHeader(name: string, value: string) {
		this.headers[name.toLowerCase()] = value;
	}

	getResponseHeader(name: string): string | null {
		return this.responseHeaders[name.toLowerCase()] ?? null;
	}

	send(body: unknown) {
		this.body = body;
	}

	abort() {
		this.aborted = true;
		this.onabort?.();
	}

	respond(status: number, payload: unknown, contentType = 'application/json') {
		this.status = status;
		this.responseHeaders['content-type'] = contentType;
		this.responseText = typeof payload === 'string' ? payload : JSON.stringify(payload);
		this.onload?.();
	}

	progress(loaded: number, total: number) {
		this.upload.onprogress?.({
			lengthComputable: true,
			loaded,
			total
		} as ProgressEvent);
	}
}

describe('uploadImage (#1208)', () => {
	beforeEach(() => {
		vi.stubGlobal('window', {});
		vi.stubGlobal('XMLHttpRequest', FakeXMLHttpRequest);
		FakeXMLHttpRequest.last = null;
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
	});

	it('sends metadata before the file with the multipart CSRF marker', async () => {
		const file = new File(['QFI\u00fb'], 'disk.qcow2', { type: 'application/octet-stream' });
		const promise = uploadImage(
			{
				file,
				name: 'ubuntu-22.04',
				node_id: 'node-1',
				expected_sha256: 'sha256:' + 'a'.repeat(64),
				os: 'linux',
				architecture: 'x86_64'
			},
			'session-token'
		);
		const xhr = FakeXMLHttpRequest.last!;
		expect(xhr.method).toBe('POST');
		expect(xhr.url).toBe('/v1/images/upload');
		expect(xhr.withCredentials).toBe(true);
		expect(xhr.headers['x-csrf-token']).toBeTruthy();
		expect(xhr.headers.authorization).toBe('Bearer session-token');
		const form = xhr.body as FormData;
		const keys = Array.from(form.keys());
		const fileIndex = keys.indexOf('file');
		expect(fileIndex).toBeGreaterThan(0);
		expect(keys.slice(0, fileIndex)).toEqual(
			expect.arrayContaining([
				'name',
				'node_id',
				'expected_size_bytes',
				'format',
				'expected_sha256',
				'os',
				'architecture'
			])
		);
		for (const key of keys.filter((key) => key !== 'file')) {
			expect(['name', 'node_id', 'expected_size_bytes', 'format', 'expected_sha256', 'os', 'architecture']).toContain(key);
		}
		expect(keys[keys.length - 1]).toBe('file');
		expect(form.get('name')).toBe('ubuntu-22.04');
		expect(form.get('node_id')).toBe('node-1');
		expect(form.get('expected_size_bytes')).toBe(String(file.size));
		expect(form.get('format')).toBe('qcow2');

		xhr.respond(200, {
			image_id: 'img-1',
			name: 'ubuntu-22.04',
			node_id: 'node-1',
			format: 'qcow2',
			size_bytes: file.size,
			checksum: 'sha256:' + 'a'.repeat(64),
			source_url: '/var/lib/chv/stord/images/img-1.qcow2',
			status: 'available'
		});
		await expect(promise).resolves.toMatchObject({ image_id: 'img-1', node_id: 'node-1' });
	});

	it('reports upload progress and honors cancellation', async () => {
		const file = new File(['abc'], 'disk.qcow2');
		const controller = new AbortController();
		const onProgress = vi.fn();
		const promise = uploadImage(
			{ file, name: 'disk', node_id: 'node-1' },
			undefined,
			{ signal: controller.signal, onProgress }
		);
		const assertion = expect(promise).rejects.toMatchObject({
			status: 408,
			code: 'UPLOAD_CANCELLED'
		});
		const xhr = FakeXMLHttpRequest.last!;
		xhr.progress(5, 10);
		expect(onProgress).toHaveBeenCalledWith({ loaded: 5, total: 10, percent: 50 });
		controller.abort();
		expect(xhr.aborted).toBe(true);
		await assertion;
	});

	it('maps a streaming storage refusal to BFFError', async () => {
		const file = new File(['abc'], 'disk.qcow2');
		const promise = uploadImage({ file, name: 'disk', node_id: 'node-1' });
		const xhr = FakeXMLHttpRequest.last!;
		xhr.respond(409, { message: 'image is still referenced', code: 'IMAGE_IN_USE' });
		await expect(promise).rejects.toBeInstanceOf(BFFError);
		await expect(promise).rejects.toMatchObject({
			status: 409,
			code: 'IMAGE_IN_USE',
			message: 'image is still referenced'
		});
	});

	it('times out when progress stalls', async () => {
		vi.useFakeTimers();
		const file = new File(['abc'], 'disk.qcow2');
		const promise = uploadImage(
			{ file, name: 'disk', node_id: 'node-1' },
			undefined,
			{ idleTimeoutMs: 25 }
		);
		const assertion = expect(promise).rejects.toMatchObject({
			status: 408,
			code: 'UPLOAD_TIMEOUT'
		});
		const xhr = FakeXMLHttpRequest.last!;
		await vi.advanceTimersByTimeAsync(25);
		expect(xhr.aborted).toBe(true);
		await assertion;
	});


	it('sends a caller idempotency key as both header and metadata before the file', async () => {
		const file = new File(['abc'], 'disk.qcow2');
		const promise = uploadImage({
			file,
			name: 'disk',
			node_id: 'node-1',
			idempotency_key: 'upload-retry-1'
		});
		const xhr = FakeXMLHttpRequest.last!;
		expect(xhr.headers['idempotency-key']).toBe('upload-retry-1');
		const form = xhr.body as FormData;
		const keys = Array.from(form.keys());
		expect(keys.indexOf('idempotency_key')).toBeGreaterThanOrEqual(0);
		expect(keys.indexOf('idempotency_key')).toBeLessThan(keys.indexOf('file'));
		expect(form.get('idempotency_key')).toBe('upload-retry-1');
		xhr.respond(200, { image_id: 'img-1', replayed: true, idempotency_key: 'upload-retry-1' });
		await expect(promise).resolves.toMatchObject({ replayed: true });
	});

	it('sends a delete idempotency key in the body and header', async () => {
		const fetchMock = vi.fn(async () => new Response(JSON.stringify({
			deleted: true,
			image_id: 'img-1',
			replayed: true,
			artifact_deleted: true
		}), { status: 200, headers: { 'content-type': 'application/json' } }));
		vi.stubGlobal('fetch', fetchMock);
		await expect(deleteImage({ image_id: 'img-1', idempotency_key: 'delete-retry-1' }, 'tok')).resolves.toMatchObject({
			deleted: true,
			replayed: true
		});
		expect(fetchMock).toHaveBeenCalledTimes(1);
		const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
		expect(url).toContain('/v1/images/delete');
		const headers = new Headers(init.headers);
		expect(headers.get('idempotency-key')).toBe('delete-retry-1');
		expect(headers.get('authorization')).toBe('Bearer tok');
		expect(JSON.parse(String(init.body))).toEqual({
			image_id: 'img-1',
			idempotency_key: 'delete-retry-1'
		});
	});

	it('maps unsupported old-node responses to 501 FEATURE_UNAVAILABLE', async () => {
		const promise = bffUpload<unknown>('/v1/images/upload', new FormData());
		const xhr = FakeXMLHttpRequest.last!;
		xhr.respond(501, {
			message: 'image upload is not available',
			code: 'FEATURE_UNAVAILABLE'
		});
		await expect(promise).rejects.toMatchObject({
			status: 501,
			code: 'FEATURE_UNAVAILABLE'
		});
	});
});
