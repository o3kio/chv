export type UploadRequestShape = {
	fileName: string;
	fileSize: number;
	fileLastModified: number;
	name: string;
	nodeId: string;
	osFamily: string;
	architecture: string;
	checksum?: string;
};

export function uploadRequestSignature(shape: UploadRequestShape): string {
	return JSON.stringify([
		shape.fileName,
		shape.fileSize,
		shape.fileLastModified,
		shape.name,
		shape.nodeId,
		shape.osFamily,
		shape.architecture,
		shape.checksum ?? ''
	]);
}

export function createUploadIdempotencyKey(): string {
	const random =
		typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
			? crypto.randomUUID()
			: `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
	return `upload-${random}`.slice(0, 128);
}

/** Reuse one caller idempotency key while an unchanged upload is retried. */
export class UploadRetryKey {
	private key = '';
	private signature = '';

	keyFor(signature: string): string {
		if (!this.key || this.signature !== signature) {
			this.key = createUploadIdempotencyKey();
			this.signature = signature;
		}
		return this.key;
	}

	reset(): void {
		this.key = '';
		this.signature = '';
	}
}
