import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
	PNG_SIGNATURE_HEX,
	inspectScreenshotFile,
	parsePngDimensions,
	qualificationHasBlockingFailure
} from '../../../scripts/ux16-qualification-lib.mjs';

const tempDirs: string[] = [];

function makeTempDir(): string {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ux16-qualification-lib-'));
	tempDirs.push(dir);
	return dir;
}

function writePng(
	filePath: string,
	width: number,
	height: number,
	options: { badSignature?: boolean; chunkType?: string } = {}
): void {
	const header = Buffer.alloc(24);
	Buffer.from(options.badSignature ? '0000000000000000' : PNG_SIGNATURE_HEX, 'hex').copy(header, 0);
	header.writeUInt32BE(13, 8);
	header.write(options.chunkType ?? 'IHDR', 12, 'ascii');
	header.writeUInt32BE(width, 16);
	header.writeUInt32BE(height, 20);
	fs.writeFileSync(filePath, header);
}

describe('UX16 qualification verification helpers', () => {
	afterEach(() => {
		for (const dir of tempDirs.splice(0)) fs.rmSync(dir, { recursive: true, force: true });
	});

	it('decodes PNG signature and IHDR dimensions', () => {
		const dir = makeTempDir();
		const file = path.join(dir, 'valid.png');
		writePng(file, 1440, 900);
		expect(parsePngDimensions(fs.readFileSync(file))).toEqual({
			valid: true,
			width: 1440,
			height: 900,
			error: null
		});
	});

	it('rejects short headers, invalid signatures, and malformed IHDR chunks', () => {
		expect(parsePngDimensions(Buffer.alloc(10)).valid).toBe(false);
		const badSig = Buffer.alloc(24);
		expect(parsePngDimensions(badSig).valid).toBe(false);
		const badChunk = Buffer.alloc(24);
		Buffer.from(PNG_SIGNATURE_HEX, 'hex').copy(badChunk, 0);
		badChunk.writeUInt32BE(13, 8);
		badChunk.write('IDAT', 12, 'ascii');
		badChunk.writeUInt32BE(10, 16);
		badChunk.writeUInt32BE(10, 20);
		expect(parsePngDimensions(badChunk)).toMatchObject({ valid: false });
	});

	it('verifies on-disk dimensions and metadata for a captured screenshot', () => {
		const dir = makeTempDir();
		const file = path.join(dir, 'captured.png');
		writePng(file, 1280, 800);
		const inspected = inspectScreenshotFile(file, {
			name: 'captured',
			status: 'captured',
			width: 1280,
			height: 800,
			pixelWidth: 1280,
			pixelHeight: 800
		});
		expect(inspected).toMatchObject({
			status: 'captured',
			exists: true,
			bytesActual: 24,
			pngSignatureValid: true,
			actualPngWidth: 1280,
			actualPngHeight: 800,
			dimensionMatchesExpected: true,
			dimensionMatchesMetadata: true
		});
	});

	it('flags missing files and dimension mismatches', () => {
		const dir = makeTempDir();
		const missing = inspectScreenshotFile(path.join(dir, 'missing.png'), {
			name: 'missing',
			status: 'captured',
			width: 1440,
			height: 900,
			pixelWidth: 1440,
			pixelHeight: 900
		});
		expect(missing.status).toBe('missing');
		expect(missing.exists).toBe(false);

		const mismatchFile = path.join(dir, 'wrong-size.png');
		writePng(mismatchFile, 1024, 768);
		const mismatch = inspectScreenshotFile(mismatchFile, {
			name: 'wrong-size',
			status: 'captured',
			width: 1440,
			height: 900,
			pixelWidth: 1024,
			pixelHeight: 768
		});
		expect(mismatch.status).toBe('dimension-mismatch');
		expect(mismatch.dimensionMatchesExpected).toBe(false);
	});

	it('treats blocked or missing required captures as a blocking failure even if tests had no failures', () => {
		expect(
			qualificationHasBlockingFailure({
				failedTests: 0,
				playwrightExitCode: 0,
				screenshotInspection: {
					expectedCount: 42,
					verifiedCapturedCount: 42,
					blocked: [],
					invalidCount: 0,
					dimensionMismatchCount: 0,
					unreportedFiles: []
				}
			})
		).toBe(false);
		expect(
			qualificationHasBlockingFailure({
				failedTests: 0,
				playwrightExitCode: 0,
				screenshotInspection: {
					expectedCount: 42,
					verifiedCapturedCount: 6,
					blocked: [{ name: 'missing', status: 'blocked' }],
					invalidCount: 0,
					dimensionMismatchCount: 0,
					unreportedFiles: []
				}
			})
		).toBe(true);
		expect(
			qualificationHasBlockingFailure({
				failedTests: 0,
				playwrightExitCode: 0,
				screenshotInspection: {
					expectedCount: 42,
					verifiedCapturedCount: 41,
					blocked: [],
					invalidCount: 0,
					dimensionMismatchCount: 1,
					unreportedFiles: []
				}
			})
		).toBe(true);
	});
});
