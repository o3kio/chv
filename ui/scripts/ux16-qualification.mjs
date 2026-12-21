#!/usr/bin/env node
/**
 * P4-UX16 / #1133 reproducible operator qualification runner.
 *
 * Builds the UI, starts an isolated preview server, runs the deterministic
 * UX16 Playwright journeys and density measurements, and writes machine-derived
 * qualification results to docs/evidence/webui-ux/results.json (plus per-journey
 * metrics, density.json, and actual screenshots). It does not claim production
 * proof or human usability; those remain explicit limitations/pending items in
 * the evidence report.
 *
 * Usage (from anywhere; Node 22+ with ui/node_modules installed):
 *   node ui/scripts/ux16-qualification.mjs
 *   node ui/scripts/ux16-qualification.mjs --port=4650 --out=docs/evidence/webui-ux
 *   node ui/scripts/ux16-qualification.mjs --baseline=/path/to/baseline-attempt.json
 */
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
	inspectDensityFile,
	inspectScreenshotFile,
	qualificationHasBlockingFailure
} from './ux16-qualification-lib.mjs';

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(scriptDir, '..', '..');
const uiDir = path.join(repoRoot, 'ui');

function parseArgs(argv) {
	const parsed = {
		port: 4650,
		out: path.join(repoRoot, 'docs', 'evidence', 'webui-ux'),
		baseline: null,
		skipBuild: false,
		config: null
	};
	for (const arg of argv) {
		if (arg.startsWith('--port=')) parsed.port = Number(arg.slice('--port='.length));
		else if (arg.startsWith('--out=')) parsed.out = path.resolve(arg.slice('--out='.length));
		else if (arg.startsWith('--baseline=')) parsed.baseline = path.resolve(arg.slice('--baseline='.length));
		else if (arg.startsWith('--config=')) parsed.config = path.resolve(arg.slice('--config='.length));
		else if (arg === '--skip-build') parsed.skipBuild = true;
		else if (arg === '--help' || arg === '-h') {
			console.log(
				'Usage: node ui/scripts/ux16-qualification.mjs [--port=4650] [--out=docs/evidence/webui-ux] [--baseline=path] [--config=path] [--skip-build]'
			);
			process.exit(0);
		} else {
			throw new Error(`Unknown argument: ${arg}`);
		}
	}
	if (!Number.isInteger(parsed.port) || parsed.port <= 0 || parsed.port > 65535) {
		throw new Error(`Invalid --port: ${parsed.port}`);
	}
	return parsed;
}

function runCommand(command, args, options = {}) {
	const started = Date.now();
	const result = spawnSync(command, args, {
		cwd: options.cwd ?? repoRoot,
		env: { ...process.env, ...(options.env ?? {}) },
		encoding: 'utf8',
		maxBuffer: 64 * 1024 * 1024,
		timeout: options.timeout ?? 10 * 60 * 1000
	});
	const durationMs = Date.now() - started;
	return {
		command: [command, ...args].join(' '),
		cwd: options.cwd ?? repoRoot,
		exitCode: result.status,
		signal: result.signal,
		durationMs,
		stdout: result.stdout ?? '',
		stderr: result.stderr ?? '',
		error: result.error ? String(result.error.message ?? result.error) : null
	};
}

function tail(text, maxChars = 4000) {
	const value = String(text ?? '');
	if (value.length <= maxChars) return value;
	return value.slice(value.length - maxChars);
}

function sleep(ms) {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForPreview(url, child, timeoutMs = 30000) {
	const started = Date.now();
	let lastError = null;
	while (Date.now() - started < timeoutMs) {
		if (child.exitCode !== null) {
			throw new Error(`Preview server exited early with code ${child.exitCode}`);
		}
		try {
			const response = await fetch(url);
			if (response.ok) return Date.now() - started;
			lastError = new Error(`HTTP ${response.status}`);
		} catch (error) {
			lastError = error;
		}
		await sleep(250);
	}
	throw new Error(`Preview server did not become ready at ${url}: ${lastError}`);
}

function collectSpecs(suites, out = []) {
	for (const suite of suites ?? []) {
		for (const spec of suite.specs ?? []) out.push(spec);
		collectSpecs(suite.suites, out);
	}
	return out;
}

function collectPlaywrightErrors(node, out = []) {
	if (!node) return out;
	if (Array.isArray(node)) {
		for (const entry of node) collectPlaywrightErrors(entry, out);
		return out;
	}
	if (typeof node === 'string') {
		out.push(node);
		return out;
	}
	if (typeof node === 'object') {
		if (typeof node.message === 'string' && node.message.trim()) out.push(node.message);
		if (typeof node.value === 'string' && node.value.trim()) out.push(node.value);
	}
	return out;
}

function normalizePlaywrightSpec(spec) {
	const test = spec.tests?.[0];
	const results = test?.results ?? [];
	const result = results[results.length - 1];
	const errors = [];
	for (const entry of results) {
		if (entry.error?.message) errors.push(entry.error.message);
		else if (entry.error) errors.push(JSON.stringify(entry.error));
		if (Array.isArray(entry.errors)) collectPlaywrightErrors(entry.errors, errors);
	}
	const resultStatus = result?.status ?? 'unknown';
	const passed = Boolean(spec.ok) && resultStatus === 'passed';
	return {
		testTitle: spec.title,
		file: spec.file,
		line: spec.line,
		column: spec.column,
		playwrightStatus: test?.status ?? 'unknown',
		resultStatus,
		status: passed ? 'passed' : resultStatus === 'skipped' ? 'skipped' : 'failed',
		durationMs: result?.duration ?? null,
		retryCount: Math.max(results.length - 1, 0),
		errors: [...new Set(errors)]
	};
}

function readJourneyMetrics(metricsDir) {
	const metrics = [];
	if (!fs.existsSync(metricsDir)) return metrics;
	for (const file of fs.readdirSync(metricsDir).sort()) {
		if (!file.endsWith('.json')) continue;
		const fullPath = path.join(metricsDir, file);
		try {
			const parsed = JSON.parse(fs.readFileSync(fullPath, 'utf8'));
			metrics.push({ file, ...parsed });
		} catch (error) {
			metrics.push({
				file,
				journeyId: file.replace(/\.json$/, ''),
				status: 'failed',
				parseError: error instanceof Error ? error.message : String(error)
			});
		}
	}
	return metrics;
}

function summarizeConsequences(journeys) {
	const aggregate = [];
	const counts = {
		passed: 0,
		'observed-unresolved': 0,
		blocked: 0,
		pending: 0,
		total: 0
	};
	for (const journey of journeys) {
		const checklist = journey.consequenceChecklist ?? {};
		for (const [key, entry] of Object.entries(checklist)) {
			const status = entry?.status ?? 'unknown';
			if (status in counts) counts[status] += 1;
			counts.total += 1;
			aggregate.push({
				key,
				journeyId: journey.journeyId ?? null,
				testTitle: journey.testTitle ?? null,
				status,
				source: entry?.source ?? null,
				detail: entry?.detail ?? null
			});
		}
	}
	return { counts, entries: aggregate };
}

function inspectScreenshots(outDir, journeys) {
	const screenshotJourney = journeys.find((journey) => journey.journeyId === 'screenshot-matrix');
	const reported = Array.isArray(screenshotJourney?.screenshots)
		? screenshotJourney.screenshots
		: [];
	const screenshotsDir = path.join(outDir, 'screenshots');
	const filesOnDisk = fs.existsSync(screenshotsDir)
		? fs
				.readdirSync(screenshotsDir)
				.filter((name) => name.endsWith('.png'))
				.sort()
		: [];
	const files = reported.map((shot) =>
		inspectScreenshotFile(path.resolve(outDir, String(shot.file ?? '')), shot)
	);
	const reportedNames = new Set(files.map((shot) => shot.name));
	const unreportedFiles = filesOnDisk.filter((file) => !reportedNames.has(file.replace(/\.png$/, '')));
	const verifiedCaptured = files.filter(
		(shot) =>
			shot.status === 'captured' &&
			shot.exists &&
			(shot.bytesActual ?? 0) > 0 &&
			shot.pngSignatureValid &&
			shot.ihdrValid &&
			shot.dimensionMatchesExpected &&
			shot.dimensionMatchesMetadata
	).length;
	const blocked = files.filter((shot) => shot.status !== 'captured');
	const missingCount = files.filter((shot) => shot.status === 'missing').length;
	const invalidCount = files.filter((shot) => shot.status === 'invalid-png').length;
	const dimensionMismatchCount = files.filter((shot) => shot.status === 'dimension-mismatch').length;
	return {
		directory: 'screenshots',
		expectedCount: screenshotJourney?.extra?.expectedScreenshotCount ?? null,
		reportedCapturedCount: screenshotJourney?.extra?.capturedCount ?? null,
		reportedBlockedCount: screenshotJourney?.extra?.blockedCount ?? null,
		verifiedCapturedCount: verifiedCaptured,
		actualPngFiles: filesOnDisk.length,
		missingCount,
		invalidCount,
		dimensionMismatchCount,
		unreportedFiles,
		blocked,
		files
	};
}

async function main() {
	const args = parseArgs(process.argv.slice(2));
	const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ux16-qualification-'));
	const journeysDir = path.join(args.out, 'journeys');
	const screenshotsDir = path.join(args.out, 'screenshots');
	const playwrightJsonPath = path.join(tempDir, 'playwright-report.json');
	const playwrightStderrPath = path.join(tempDir, 'playwright-stderr.log');
	const densityJsonPath = path.join(tempDir, 'density-report.json');
	const densityStderrPath = path.join(tempDir, 'density-stderr.log');
	const previewLogPath = path.join(tempDir, 'preview.log');
	const densityArtifactPath = path.join(args.out, 'density.json');

	const startedAt = new Date().toISOString();
	const startedMs = Date.now();
	const commands = [];

	// Capture repository state before touching output directories so a clean
	// start is reported truthfully even when the previous evidence files are
	// tracked and will be regenerated in place.
	const head = runCommand('git', ['rev-parse', 'HEAD']);
	const subject = runCommand('git', ['show', '-s', '--format=%s', 'HEAD']);
	const status = runCommand('git', ['status', '--porcelain']);
	const dirtyEntriesRaw = status.stdout
		.split('\n')
		.map((line) => line.trimEnd())
		.filter(Boolean);
	const ignoredLocalEntries = dirtyEntriesRaw.filter((line) => /\bui\/node_modules$/.test(line));
	const dirtyEntries = dirtyEntriesRaw.filter((line) => !/\bui\/node_modules$/.test(line));
	const testedCommit = {
		sha: head.stdout.trim(),
		shortSha: head.stdout.trim().slice(0, 12),
		subject: subject.stdout.trim(),
		worktreeCleanAtStart: dirtyEntries.length === 0,
		dirtyEntriesAtStart: dirtyEntries,
		ignoredLocalEntriesAtStart: ignoredLocalEntries,
		note:
			ignoredLocalEntries.length > 0
				? 'Untracked local dependency entry ui/node_modules (directory or symlink) is excluded from the clean-tree check and is not committed.'
				: null
	};

	fs.mkdirSync(args.out, { recursive: true });
	fs.rmSync(journeysDir, { recursive: true, force: true });
	fs.mkdirSync(journeysDir, { recursive: true });
	if (!args.skipBuild) fs.rmSync(screenshotsDir, { recursive: true, force: true });
	fs.mkdirSync(screenshotsDir, { recursive: true });
	fs.rmSync(densityArtifactPath, { force: true });

	const playwrightBin = path.join(
		uiDir,
		'node_modules',
		'.bin',
		process.platform === 'win32' ? 'playwright.cmd' : 'playwright'
	);
	if (!fs.existsSync(playwrightBin)) {
		throw new Error(`Playwright binary not found at ${playwrightBin}; run npm install in ui/ first.`);
	}

	let buildResult = null;
	if (!args.skipBuild) {
		buildResult = runCommand('npm', ['--prefix', 'ui', 'run', 'build'], { cwd: repoRoot });
		commands.push({
			label: 'build',
			command: buildResult.command,
			cwd: buildResult.cwd,
			exitCode: buildResult.exitCode,
			durationMs: buildResult.durationMs,
			error: buildResult.error,
			stderrTail: buildResult.exitCode === 0 ? null : tail(buildResult.stderr)
		});
		if (buildResult.exitCode !== 0) {
			throw new Error(
				`UI build failed (exit ${buildResult.exitCode}):\n${tail(`${buildResult.stdout}\n${buildResult.stderr}`)}`
			);
		}
	}

	const previewUrl = `http://localhost:${args.port}`;
	try {
		const existing = await fetch(previewUrl);
		if (existing) {
			throw new Error(
				`Port ${args.port} is already serving HTTP ${existing.status}; stop the existing server or pass --port=<free port>.`
			);
		}
	} catch (error) {
		if (error instanceof Error && error.message.startsWith('Port ')) throw error;
		// Connection refusal is expected when the port is free.
	}

	const previewArgs = ['--prefix', 'ui', 'run', 'preview', '--', '--port', String(args.port), '--host', 'localhost'];
	const previewStarted = Date.now();
	const previewChild = spawn('npm', previewArgs, {
		cwd: repoRoot,
		env: process.env,
		detached: process.platform !== 'win32',
		stdio: ['ignore', 'pipe', 'pipe']
	});
	let previewLog = '';
	previewChild.stdout.on('data', (chunk) => {
		previewLog += chunk.toString();
	});
	previewChild.stderr.on('data', (chunk) => {
		previewLog += chunk.toString();
	});

	let previewReadyMs = null;
	let playwrightResult = null;
	let densityPlaywrightResult = null;
	try {
		try {
			previewReadyMs = await waitForPreview(previewUrl, previewChild);
		} catch (error) {
			throw new Error(`${error instanceof Error ? error.message : String(error)}\n${tail(previewLog)}`);
		}
		fs.writeFileSync(previewLogPath, previewLog);
		commands.push({
			label: 'preview',
			command: `npm ${previewArgs.join(' ')}`,
			cwd: repoRoot,
			exitCode: null,
			readyMs: previewReadyMs,
			url: previewUrl,
			error: null
		});

		const playwrightArgs = [
			'test',
			'tests/e2e/ux16-operator-qualification.spec.ts',
			...(args.config ? [`--config=${args.config}`] : []),
			'--reporter=json',
			'--workers=1',
			`--output=${path.join(tempDir, 'test-results')}`
		];
		const qualificationEnv = {
			PLAYWRIGHT_BASE_URL: previewUrl,
			PLAYWRIGHT_PORT: String(args.port),
			UX16_METRICS_DIR: journeysDir,
			UX16_SCREENSHOT_DIR: screenshotsDir
		};
		playwrightResult = runCommand(playwrightBin, playwrightArgs, {
			cwd: uiDir,
			env: qualificationEnv,
			timeout: 15 * 60 * 1000
		});
		fs.writeFileSync(playwrightJsonPath, playwrightResult.stdout);
		fs.writeFileSync(playwrightStderrPath, playwrightResult.stderr);
		commands.push({
			label: 'qualification-playwright',
			command: `${playwrightBin} ${playwrightArgs.join(' ')}`,
			cwd: uiDir,
			exitCode: playwrightResult.exitCode,
			durationMs: playwrightResult.durationMs,
			env: qualificationEnv,
			error: playwrightResult.error,
			stderrTail: playwrightResult.exitCode === 0 ? null : tail(playwrightResult.stderr)
		});

		const densityArgs = [
			'test',
			'tests/e2e/ux16-density.spec.ts',
			...(args.config ? [`--config=${args.config}`] : []),
			'--reporter=json',
			'--workers=1',
			`--output=${path.join(tempDir, 'density-test-results')}`
		];
		const densityEnv = {
			PLAYWRIGHT_BASE_URL: previewUrl,
			PLAYWRIGHT_PORT: String(args.port),
			UX16_DENSITY_OUT: args.out,
			UX16_DENSITY_FILENAME: 'density.json'
		};
		densityPlaywrightResult = runCommand(playwrightBin, densityArgs, {
			cwd: uiDir,
			env: densityEnv,
			timeout: 15 * 60 * 1000
		});
		fs.writeFileSync(densityJsonPath, densityPlaywrightResult.stdout);
		fs.writeFileSync(densityStderrPath, densityPlaywrightResult.stderr);
		commands.push({
			label: 'density-playwright',
			command: `${playwrightBin} ${densityArgs.join(' ')}`,
			cwd: uiDir,
			exitCode: densityPlaywrightResult.exitCode,
			durationMs: densityPlaywrightResult.durationMs,
			env: densityEnv,
			error: densityPlaywrightResult.error,
			stderrTail: densityPlaywrightResult.exitCode === 0 ? null : tail(densityPlaywrightResult.stderr)
		});
	} finally {
		if (previewChild.exitCode === null) {
			try {
				if (process.platform !== 'win32' && previewChild.pid) {
					process.kill(-previewChild.pid, 'SIGTERM');
				} else {
					previewChild.kill('SIGTERM');
				}
			} catch {
				// Server already gone.
			}
		}
	}
	fs.writeFileSync(previewLogPath, previewLog);

	if (!playwrightResult) throw new Error('Playwright qualification did not run.');

	let report;
	try {
		report = JSON.parse(playwrightResult.stdout);
	} catch (error) {
		throw new Error(
			`Could not parse Playwright JSON reporter output: ${error instanceof Error ? error.message : String(error)}\nSTDOUT tail:\n${tail(playwrightResult.stdout)}\nSTDERR tail:\n${tail(playwrightResult.stderr)}`
		);
	}

	const playwrightTests = collectSpecs(report.suites).map(normalizePlaywrightSpec);
	const playwrightGlobalErrors = collectPlaywrightErrors(report.errors);

	let densityReport = null;
	let densityReportError = null;
	if (densityPlaywrightResult) {
		try {
			densityReport = JSON.parse(densityPlaywrightResult.stdout);
		} catch (error) {
			densityReportError = `Could not parse density Playwright JSON reporter output: ${error instanceof Error ? error.message : String(error)}`;
		}
	}
	const densityTests = densityReport
		? collectSpecs(densityReport.suites).map(normalizePlaywrightSpec)
		: [];
	const densityGlobalErrors = densityReport ? collectPlaywrightErrors(densityReport.errors) : [];
	const densityArtifact = inspectDensityFile(densityArtifactPath);
	const densityVerified =
		Boolean(densityPlaywrightResult) &&
		densityPlaywrightResult.exitCode === 0 &&
		!densityReportError &&
		densityGlobalErrors.length === 0 &&
		densityTests.length > 0 &&
		densityTests.every((testResult) => testResult.status === 'passed') &&
		densityArtifact.status === 'valid';
	const densityInspection = {
		artifact: path.relative(repoRoot, densityArtifactPath),
		...densityArtifact,
		artifactStatus: densityArtifact.status,
		status: densityVerified ? 'verified' : 'failed',
		playwrightExitCode: densityPlaywrightResult?.exitCode ?? null,
		playwrightTests: densityTests,
		playwrightGlobalErrors: densityGlobalErrors,
		reportError: densityReportError
	};
	const metricFiles = readJourneyMetrics(journeysDir);
	const metricsByTestTitle = new Map();
	for (const metric of metricFiles) {
		if (metric.testTitle) metricsByTestTitle.set(metric.testTitle, metric);
	}

	const journeys = playwrightTests.map((testResult) => {
		const metric = metricsByTestTitle.get(testResult.testTitle) ?? null;
		const status =
			testResult.status === 'passed' && metric?.status === 'passed'
				? 'passed'
				: testResult.status === 'skipped'
					? 'skipped'
					: 'failed';
		return {
			journeyId: metric?.journeyId ?? null,
			testTitle: testResult.testTitle,
			title: metric?.title ?? null,
			persona: metric?.persona ?? null,
			role: metric?.role ?? null,
			theme: metric?.theme ?? null,
			viewport: metric?.viewport ?? null,
			status,
			playwrightStatus: testResult.status,
			resultStatus: testResult.resultStatus,
			metricStatus: metric?.status ?? 'missing',
			durationMs: metric?.durationMs ?? null,
			playwrightDurationMs: testResult.durationMs,
			startedAt: metric?.startedAt ?? null,
			finishedAt: metric?.finishedAt ?? null,
			errors: testResult.errors,
			checks: metric?.checks ?? [],
			consequenceChecklist: metric?.consequenceChecklist ?? {},
			sessionMetrics: metric?.sessionMetrics ?? null,
			observedMutationSummary: metric?.observedMutationSummary ?? null,
			unresolvedFindings: metric?.unresolvedFindings ?? [],
			screenshots: metric?.screenshots ?? [],
			extra: metric?.extra ?? {},
			metricFile: metric?.file ?? null,
			parseError: metric?.parseError ?? null
		};
	});

	const unmatchedMetricFiles = metricFiles
		.filter((metric) => !playwrightTests.some((testResult) => testResult.testTitle === metric.testTitle))
		.map((metric) => metric.file);

	const consequenceChecklist = summarizeConsequences(journeys);
	const screenshotInspection = inspectScreenshots(args.out, journeys);

	const failures = [];
	for (const journey of journeys) {
		if (journey.status !== 'passed') {
			failures.push({
				kind: 'journey-failed',
				journeyId: journey.journeyId,
				testTitle: journey.testTitle,
				status: journey.status,
				errors: journey.errors
			});
		}
		for (const finding of journey.unresolvedFindings ?? []) {
			failures.push({
				kind: 'unresolved-finding',
				journeyId: journey.journeyId,
				testTitle: journey.testTitle,
				...finding
			});
		}
	}
	if (screenshotInspection.expectedCount !== screenshotInspection.verifiedCapturedCount) {
		failures.push({
			kind: 'screenshot-count-mismatch',
			detail: `Expected ${screenshotInspection.expectedCount} screenshots, verified ${screenshotInspection.verifiedCapturedCount} captured PNG files on disk, ${screenshotInspection.blocked.length} blocked.`
		});
	}
	if (screenshotInspection.blocked.length > 0 || screenshotInspection.invalidCount > 0) {
		failures.push({
			kind: 'screenshot-verification-failed',
			detail: `Screenshot verification found ${screenshotInspection.missingCount} missing, ${screenshotInspection.invalidCount} invalid PNG, ${screenshotInspection.dimensionMismatchCount} dimension mismatch, and ${screenshotInspection.reportedBlockedCount ?? 0} reported blocked capture(s).`
		});
	}
	if (screenshotInspection.unreportedFiles.length > 0) {
		failures.push({
			kind: 'screenshot-unreported-files',
			detail: `Screenshot directory contains ${screenshotInspection.unreportedFiles.length} unreported PNG file(s): ${screenshotInspection.unreportedFiles.join(', ')}`
		});
	}
	if (unmatchedMetricFiles.length > 0) {
		failures.push({
			kind: 'unmatched-metric-files',
			detail: `Metric files without a matching Playwright test: ${unmatchedMetricFiles.join(', ')}`
		});
	}
	for (const error of playwrightGlobalErrors) {
		failures.push({ kind: 'playwright-global-error', detail: error });
	}
	if (playwrightResult.exitCode !== 0) {
		failures.push({
			kind: 'playwright-nonzero-exit',
			detail: `Playwright exited with code ${playwrightResult.exitCode}`
		});
	}
	if (!densityVerified) {
		const densityErrors = [
			...(densityReportError ? [densityReportError] : []),
			...densityArtifact.errors,
			...densityGlobalErrors,
			...densityTests
				.filter((testResult) => testResult.status !== 'passed')
				.flatMap((testResult) => testResult.errors)
		];
		failures.push({
			kind: 'density-verification-failed',
			detail: `Density measurement did not verify (exit ${densityPlaywrightResult?.exitCode ?? 'not-run'}, artifact ${densityArtifact.status}).${densityErrors.length ? ` ${densityErrors.join('; ')}` : ''}`
		});
	}

	let baselinePath = args.baseline ?? path.join(args.out, 'baseline-attempt.json');
	let baselineRun;
	if (fs.existsSync(baselinePath)) {
		try {
			const parsed = JSON.parse(fs.readFileSync(baselinePath, 'utf8'));
			if (path.dirname(baselinePath) !== args.out) {
				const copiedBaseline = path.join(args.out, 'baseline-attempt.json');
				if (baselinePath !== copiedBaseline) fs.copyFileSync(baselinePath, copiedBaseline);
				baselinePath = copiedBaseline;
			}
			baselineRun = {
				status: parsed.status ?? 'recorded',
				artifact: path.relative(repoRoot, baselinePath),
				...parsed
			};
		} catch (error) {
			baselineRun = {
				status: 'unavailable-blocked',
				artifact: path.relative(repoRoot, baselinePath),
				reason: `Baseline artifact could not be parsed: ${error instanceof Error ? error.message : String(error)}`
			};
		}
	} else {
		baselineRun = {
			status: 'not-run',
			reason:
				'No baseline attempt artifact was supplied for this run; baseline timings and results are unavailable and are not inferred.'
		};
	}

	const finishedMs = Date.now();
	const humanStudy = {
		status: 'PENDING — NOT RUN',
		participants: {
			unfamiliarInfrastructureUsersRequired: 3,
			experiencedOperatorsRequired: 2,
			recruited: 0,
			completed: 0,
			note: 'Targets require at least three infrastructure users unfamiliar with CHV and two experienced operators where available; no participants have been recruited or run.'
		},
		targets: {
			unassistedCompletion: '>=90% of common tasks completed unassisted',
			accidentalDestructiveSubmission: '0 accidental destructive submissions',
			stateExplanation: 'Correct desired vs observed vs stale/unknown state explanation',
			findInstance: 'Find an instance through one search entry',
			taskContext: 'Reach task context in one activation from the task tray or resource timeline/detail',
			technicalDetails: 'Reach attachments/placement technical details in one disclosure'
		},
		protocol: [
			'Recruit at least 3 participants unfamiliar with CHV/infrastructure operations and 2 experienced operators where available; record roles and prior experience without fabricated data.',
			'Run moderated task sessions on a clean seeded build using the documented fixture or lab environment; give no coaching unless the participant is blocked, and record assistance separately.',
			'Tasks: find an instance via search, create from image with guided provisioning, explain an unknown/stale instance state, diagnose a failed operation from tray/resource, inspect attachments/placement through technical details, migrate with downtime warning, perform bounded bulk action safely, and review architecture drift.',
			'Record task completion, time-on-task, errors, navigation/click counts, whether the participant reached task context in one activation, opened technical details in one disclosure, used one search entry, and could explain consequences/downtime/non-auto-apply behavior.',
			'Measure accidental destructive submissions (including deleted/forced/migrated without confirmation) and stop/retest any participant who encounters a real destructive defect.',
			'Include manual keyboard-only and screen-reader passes (for example NVDA/JAWS/VoiceOver/Orca) separate from automated Axe checks.',
			'Do not publish improvement or timing claims until human sessions actually run; keep #1133/#1117 honest about unmet human qualification.'
		],
		manualKeyboardScreenReaderVerification: 'PENDING — NOT RUN (automated keyboard/focus checks do not replace manual screen-reader verification)'
	};

	const results = {
		schema_version: 1,
		generatedAt: new Date().toISOString(),
		runner: {
			script: 'ui/scripts/ux16-qualification.mjs',
			node: process.version,
			platform: `${process.platform} ${process.arch}`,
			invocation: process.argv.join(' ')
		},
		testedCommit,
		fixture: {
			files: [
				'ui/tests/e2e/ux16-qualification-fixtures.ts',
				'ui/tests/e2e/ux16-operator-qualification.spec.ts',
				'ui/tests/e2e/ux16-density.spec.ts'
			],
			dataset: {
				instances: 120,
				hosts: 4,
				tasks: 3,
				themeNow: '2026-12-20T12:00:00.000Z',
				targetInstance: 'vm-047 checkout-api-047 on node-2',
				unobservedInstance: 'vm-063 ledger-worker-063 on node-3',
				roles: ['admin', 'operator', 'viewer'],
				roleSelectionModel:
					'Client-side only: the fixture sets the chv_role cookie consumed by the UI. Mocked BFF/API responses are identical across roles and do not enforce server-side authorization.',
				modes:
					'Mixed observed/desired/failed/unobserved states, delayed/failed mutation gates, bounded concurrency, drift report, and deterministic task/event data mocked through Playwright routes.'
			},
			note: 'All journeys run against mocked BFF/API responses in a browser preview build; no live host, control plane, or production service is mutated.'
		},
		commands,
		summary: {
			startedAt,
			finishedAt: new Date().toISOString(),
			durationMs: finishedMs - startedMs,
			totalTests: journeys.length,
			passedTests: journeys.filter((journey) => journey.status === 'passed').length,
			failedTests: journeys.filter((journey) => journey.status === 'failed').length,
			skippedTests: journeys.filter((journey) => journey.status === 'skipped').length,
			playwrightExitCode: playwrightResult.exitCode,
			playwrightStats: report.stats ?? null,
			consequenceChecklist: consequenceChecklist.counts,
			screenshotExpectedCount: screenshotInspection.expectedCount,
			screenshotVerifiedCapturedCount: screenshotInspection.verifiedCapturedCount,
			screenshotBlockedCount: screenshotInspection.blocked.length,
			densityStatus: densityInspection.status,
			densityMeasurementCount: densityInspection.measurementCount,
			densityExpectedMeasurementCount: densityInspection.expectedMeasurementCount,
			unresolvedFindingCount: journeys.reduce(
				(total, journey) => total + (journey.unresolvedFindings?.length ?? 0),
				0
			)
		},
		automatedMetricsNote:
			'Click, key-activation and navigation counts come from browser event instrumentation during automated route-click journeys. They are not human usability, effort, comprehension, or time-on-task measurements.',
		journeys,
		consequenceChecklist: {
			counts: consequenceChecklist.counts,
			note:
				'Entries are derived from assertions/observed output recorded by the journey run. observed-unresolved entries are real findings; blocked entries mean required evidence was not produced; pending entries have not been verified.',
			entries: consequenceChecklist.entries
		},
		screenshots: screenshotInspection,
		density: densityInspection,
		failuresAndUnresolvedFindings: failures,
		baselineRun,
		humanUsability: humanStudy,
		limitations: [
			'Mocked browser tests and route assertions are not production proof and do not verify real control-plane/agent/Cloud Hypervisor behavior.',
			'Automated click/key-activation counts are not human usability metrics; timings are wall-clock test runtimes, not human task times.',
			'Automated density measurements are rendered browser geometry at 1440x900 and 1280x800; they do not substitute for operator or assistive-technology validation.',
			'Axe accessibility checks exclude color-contrast (owned by UX02 #1119) and do not replace manual keyboard/screen-reader verification.',
			'Human usability study participants, completion rates, timings, and feedback are PENDING/NOT RUN.',
			'Role authorization evidence exercises client-side UI gating via the chv_role cookie only; mocked BFF responses are identical across roles and server-side authorization enforcement is not verified.',
			'Baseline metrics are recorded only if an isolated baseline attempt actually ran; otherwise they are explicitly unavailable/blocked and are not inferred.'
		]
	};

	fs.writeFileSync(path.join(args.out, 'results.json'), `${JSON.stringify(results, null, 2)}\n`);

	console.log(
		JSON.stringify(
			{
				out: path.join(args.out, 'results.json'),
				testedCommit: testedCommit.sha,
				tests: results.summary.totalTests,
				passed: results.summary.passedTests,
				failed: results.summary.failedTests,
				screenshots: `${results.summary.screenshotVerifiedCapturedCount}/${results.summary.screenshotExpectedCount}`,
				density: `${densityInspection.status} (${densityInspection.measurementCount}/${densityInspection.expectedMeasurementCount})`,
				consequences: results.summary.consequenceChecklist,
				unresolvedFindings: results.summary.unresolvedFindingCount,
				baselineStatus: baselineRun.status
			},
			null,
			2
		)
	);

	if (
		qualificationHasBlockingFailure({
			failedTests: results.summary.failedTests,
			playwrightExitCode: playwrightResult.exitCode,
			screenshotInspection,
			densityInspection,
			unmatchedMetricFiles,
			playwrightGlobalErrors
		})
	) {
		process.exitCode = 1;
	}
}

main().catch((error) => {
	console.error(error instanceof Error ? error.stack ?? error.message : String(error));
	process.exitCode = 1;
});
