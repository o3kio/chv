import { bffFetch, bffUpload, type BffUploadOptions } from './client';
import { BFFEndpoints } from './endpoints';
import type {
	ImportImageRequest,
	ImportImageResponse,
	DeleteImageRequest,
	DeleteImageResponse,
	UploadImageInput,
	UploadImageResponse
} from './types';

export async function listImages(token?: string): Promise<{
	items: Record<string, unknown>[];
	page: { page: number; page_size: number; total_items: number };
	filters: { applied: Record<string, string> } | null;
}> {
	return bffFetch(BFFEndpoints.listImages, {
		method: 'POST',
		body: JSON.stringify({}),
		token
	});
}

export async function importImage(
	req: ImportImageRequest,
	token?: string
): Promise<ImportImageResponse> {
	return bffFetch<ImportImageResponse>(BFFEndpoints.importImage, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function uploadImage(
	input: UploadImageInput,
	token?: string,
	options: Pick<BffUploadOptions, 'signal' | 'onProgress' | 'idleTimeoutMs'> = {}
): Promise<UploadImageResponse> {
	const form = new FormData();
	// Metadata must precede the file field; the BFF rejects trailing fields so
	// that size/node/format validation happens before any bytes are streamed.
	form.append('name', input.name);
	form.append('node_id', input.node_id);
	form.append('expected_size_bytes', String(input.expected_size_bytes ?? input.file.size));
	form.append('format', input.format ?? 'qcow2');
	if (input.expected_sha256?.trim()) {
		form.append('expected_sha256', input.expected_sha256.trim());
	}
	if (input.os?.trim()) form.append('os', input.os.trim());
	if (input.architecture?.trim()) form.append('architecture', input.architecture.trim());
	const idempotencyKey = input.idempotency_key?.trim();
	if (idempotencyKey) {
		form.append('idempotency_key', idempotencyKey);
	}
	form.append('file', input.file, input.file.name);

	return bffUpload<UploadImageResponse>(BFFEndpoints.uploadImage, form, {
		token,
		...options,
		...(idempotencyKey ? { headers: { 'Idempotency-Key': idempotencyKey } } : {})
	});
}

export async function deleteImage(
	req: DeleteImageRequest,
	token?: string
): Promise<DeleteImageResponse> {
	const idempotencyKey = req.idempotency_key?.trim();
	return bffFetch<DeleteImageResponse>(BFFEndpoints.deleteImage, {
		method: 'POST',
		body: JSON.stringify(req),
		token,
		...(idempotencyKey ? { headers: { 'Idempotency-Key': idempotencyKey } } : {})
	});
}


export type RegisterIsoMediaRequest = {
	source_path: string;
	name?: string;
	node_id?: string;
	read_only?: true;
};

export type RegisterIsoMediaResponse = {
	image_id: string;
	name: string;
	display_name: string;
	source_path: string;
	source_url: string;
	format: string;
	image_type: string;
	status: string;
	node_id: string | null;
	read_only: boolean;
};

export async function registerIsoMedia(
	req: RegisterIsoMediaRequest,
	token?: string
): Promise<RegisterIsoMediaResponse> {
	return bffFetch<RegisterIsoMediaResponse>(BFFEndpoints.registerIsoMedia, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}
