/**
 * Verification helpers shared by the UX16 qualification runner and its unit
 * tests. The PNG checks decode the actual file signature and IHDR chunk so
 * captured artifacts are verified on disk rather than trusted from metadata.
 */
import fs from 'node:fs';

export const PNG_SIGNATURE_HEX = '89504e470d0a1a0a';

/**
 * @param {Buffer | Uint8Array | null | undefined} buffer
 * @returns {{ valid: boolean, width: number | null, height: number | null, error: string | null }}
 */
export function parsePngDimensions(buffer) {
	if (!buffer || typeof buffer.length !== 'number' || buffer.length < 24) {
		return {
			valid: false,
			width: null,
			height: null,
			error: 'PNG file is shorter than the 24-byte signature + IHDR header'
		};
	}
	if (buffer.subarray(0, 8).toString('hex') !== PNG_SIGNATURE_HEX) {
		return { valid: false, width: null, height: null, error: 'Invalid PNG signature' };
	}
	const chunkLength = buffer.readUInt32BE(8);
	const chunkType = buffer.subarray(12, 16).toString('ascii');
	if (chunkLength !== 13 || chunkType !== 'IHDR') {
		return {
			valid: false,
			width: null,
			height: null,
			error: `Expected 13-byte IHDR chunk, found length ${chunkLength} type "${chunkType}"`
		};
	}
	const width = buffer.readUInt32BE(16);
	const height = buffer.readUInt32BE(20);
	if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width <= 0 || height <= 0) {
		return {
			valid: false,
			width: null,
			height: null,
			error: `Invalid PNG dimensions ${width}x${height}`
		};
	}
	return { valid: true, width, height, error: null };
}

/**
 * Verify a reported screenshot against the bytes on disk.
 *
 * @param {string} absolutePath
 * @param {Record<string, any>} shot
 */
export function inspectScreenshotFile(absolutePath, shot) {
	const exists = fs.existsSync(absolutePath);
	let bytesActual = null;
	let png = {
		valid: false,
		width: null,
		height: null,
		error: exists ? 'PNG header was not readable' : 'Screenshot file is missing'
	};
	if (exists) {
		const stat = fs.statSync(absolutePath);
		bytesActual = stat.isFile() ? stat.size : null;
		if (!stat.isFile()) {
			png = { valid: false, width: null, height: null, error: 'Screenshot path is not a file' };
		} else if (bytesActual > 0) {
			const header = Buffer.alloc(24);
			let fd = null;
			try {
				fd = fs.openSync(absolutePath, 'r');
				const read = fs.readSync(fd, header, 0, 24, 0);
				png = parsePngDimensions(header.subarray(0, read));
			} catch (error) {
				png = {
					valid: false,
					width: null,
					height: null,
					error: error instanceof Error ? error.message : String(error)
				};
			} finally {
				if (fd !== null) fs.closeSync(fd);
			}
		}
	}

	const expectedWidth = typeof shot.width === 'number' ? shot.width : null;
	const expectedHeight = typeof shot.height === 'number' ? shot.height : null;
	const metadataWidth = typeof shot.pixelWidth === 'number' ? shot.pixelWidth : null;
	const metadataHeight = typeof shot.pixelHeight === 'number' ? shot.pixelHeight : null;
	const dimensionMatchesExpected =
		png.valid &&
		(expectedWidth === null || png.width === expectedWidth) &&
		(expectedHeight === null || png.height === expectedHeight);
	const dimensionMatchesMetadata =
		png.valid &&
		metadataWidth !== null &&
		metadataHeight !== null &&
		png.width === metadataWidth &&
		png.height === metadataHeight;

	let status = shot.status ?? 'unknown';
	if (status === 'captured') {
		if (!exists || !bytesActual) status = 'missing';
		else if (!png.valid) status = 'invalid-png';
		else if (!dimensionMatchesExpected || !dimensionMatchesMetadata) status = 'dimension-mismatch';
	}

	return {
		...shot,
		status,
		exists,
		bytesActual,
		pngSignatureValid: png.valid,
		ihdrValid: png.valid,
		actualPngWidth: png.width,
		actualPngHeight: png.height,
		pngError: png.error,
		expectedWidth,
		expectedHeight,
		metadataWidth,
		metadataHeight,
		dimensionMatchesExpected,
		dimensionMatchesMetadata
	};
}

/**
 * Verify the machine-readable density artifact produced by
 * `ux16-density.spec.ts` on disk.
 *
 * @param {string} absolutePath
 */
export function inspectDensityFile(absolutePath) {
	const expectedThemes = ['light', 'dark'];
	const expectedViewports = ['1440x900', '1280x800'];
	if (!fs.existsSync(absolutePath)) {
		return {
			status: 'missing',
			exists: false,
			errors: ['density.json is missing'],
			generatedAt: null,
			browser: null,
			themes: [],
			viewports: [],
			measurementCount: 0,
			expectedMeasurementCount: expectedThemes.length * expectedViewports.length
		};
	}
	let parsed;
	try {
		parsed = JSON.parse(fs.readFileSync(absolutePath, 'utf8'));
	} catch (error) {
		return {
			status: 'invalid',
			exists: true,
			errors: [`density.json could not be parsed: ${error instanceof Error ? error.message : String(error)}`],
			generatedAt: null,
			browser: null,
			themes: [],
			viewports: [],
			measurementCount: 0,
			expectedMeasurementCount: expectedThemes.length * expectedViewports.length
		};
	}
	const errors = [];
	if (parsed?.schema_version !== 2) errors.push('schema_version is not 2');
	if (!Array.isArray(parsed?.themes)) errors.push('themes is not an array');
	if (!Array.isArray(parsed?.viewports)) errors.push('viewports is not an array');
	const measurements = Array.isArray(parsed?.measurements) ? parsed.measurements : [];
	if (!Array.isArray(parsed?.measurements)) errors.push('measurements is not an array');
	const seen = new Map();
	for (const [index, entry] of measurements.entries()) {
		if (!entry || typeof entry !== 'object') {
			errors.push(`measurements[${index}] is not an object`);
			continue;
		}
		if (typeof entry.viewport !== 'string') errors.push(`measurements[${index}].viewport is missing`);
		if (typeof entry.theme !== 'string') errors.push(`measurements[${index}].theme is missing`);
		if (!entry.inventory || typeof entry.inventory !== 'object') {
			errors.push(`measurements[${index}].inventory is missing`);
		}
		if (!entry.instanceDetail || typeof entry.instanceDetail !== 'object') {
			errors.push(`measurements[${index}].instanceDetail is missing`);
		}
		const key = `${entry.viewport}:${entry.theme}`;
		if (seen.has(key)) errors.push(`duplicate measurement ${key}`);
		seen.set(key, true);
	}
	for (const viewport of expectedViewports) {
		for (const theme of expectedThemes) {
			const key = `${viewport}:${theme}`;
			if (!seen.has(key)) errors.push(`missing measurement ${key}`);
		}
	}
	const expectedMeasurementCount = expectedThemes.length * expectedViewports.length;
	if (measurements.length !== expectedMeasurementCount) {
		errors.push(`expected ${expectedMeasurementCount} measurements, found ${measurements.length}`);
	}
	return {
		status: errors.length === 0 ? 'valid' : 'invalid',
		exists: true,
		errors,
		generatedAt: typeof parsed?.generatedAt === 'string' ? parsed.generatedAt : null,
		browser: typeof parsed?.browser === 'string' ? parsed.browser : null,
		themes: Array.isArray(parsed?.themes) ? parsed.themes : [],
		viewports: Array.isArray(parsed?.viewports) ? parsed.viewports : [],
		measurementCount: measurements.length,
		expectedMeasurementCount
	};
}

/**
 * @param {{
 *   failedTests?: number,
 *   playwrightExitCode?: number | null,
 *   screenshotInspection?: Record<string, any> | null,
 *   densityInspection?: Record<string, any> | null,
 *   unmatchedMetricFiles?: string[],
 *   playwrightGlobalErrors?: string[]
 * }} input
 */
export function qualificationHasBlockingFailure({
	failedTests = 0,
	playwrightExitCode = 0,
	screenshotInspection = null,
	densityInspection = null,
	unmatchedMetricFiles = [],
	playwrightGlobalErrors = []
}) {
	if (
		failedTests > 0 ||
		playwrightExitCode !== 0 ||
		unmatchedMetricFiles.length > 0 ||
		playwrightGlobalErrors.length > 0 ||
		densityInspection?.status !== 'verified'
	) {
		return true;
	}
	if (!screenshotInspection) return true;
	const expectedCount = screenshotInspection.expectedCount;
	return (
		typeof expectedCount !== 'number' ||
		screenshotInspection.verifiedCapturedCount !== expectedCount ||
		(screenshotInspection.blocked?.length ?? 0) > 0 ||
		(screenshotInspection.invalidCount ?? 0) > 0 ||
		(screenshotInspection.dimensionMismatchCount ?? 0) > 0 ||
		(screenshotInspection.unreportedFiles?.length ?? 0) > 0
	);
}
