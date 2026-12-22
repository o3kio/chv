import { test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import {
	createQualificationFixture,
	gotoQualificationPage,
	type QualificationRole,
	type QualificationTheme
} from './ux16-qualification-fixtures';

/**
 * Manual ED12 (#1187) operator / screen-reader session harness. Skipped unless
 * UX16_SESSION is set. Serves the deterministic UX16 fixture to a headed
 * browser for a human; it asserts nothing. Every non-GET request is appended
 * to <out>/<session>.jsonl as it happens, for accidental-submission review.
 */
const SESSION = process.env.UX16_SESSION;

test.skip(!SESSION, 'Manual session harness: set UX16_SESSION and run with --headed.');

test('ux16 manual operator session', async ({ page }) => {
	test.setTimeout(0);
	const outDir = process.env.UX16_SESSION_OUT ?? path.resolve('test-results/ux16-sessions');
	fs.mkdirSync(outDir, { recursive: true });
	const logPath = path.join(outDir, `${SESSION}.jsonl`);
	const log = (entry: Record<string, unknown>) =>
		fs.appendFileSync(logPath, JSON.stringify({ at: new Date().toISOString(), ...entry }) + '\n');

	const fixture = createQualificationFixture();
	const role = (process.env.UX16_SESSION_ROLE ?? 'operator') as QualificationRole;
	const theme = (process.env.UX16_SESSION_THEME ?? 'light') as QualificationTheme;

	page.on('request', (request) => {
		if (request.method() !== 'GET') {
			log({ kind: 'write-request', method: request.method(), url: new URL(request.url()).pathname, body: request.postData() });
		}
	});
	log({ kind: 'session-start', role, theme });

	await fixture.install(page, { role, theme, viewport: { width: 1440, height: 900 } });
	await gotoQualificationPage(page, '/');

	// Optional exception state: after a delay, fixture reads return 503 so the
	// next Refresh shows the stale notice over last-known data (as in the
	// stale-unknown-offline journey). Facilitator then clicks Refresh.
	const offlineAfterMs = Number(process.env.UX16_SESSION_OFFLINE_AFTER_MS ?? '');
	if (Number.isFinite(offlineAfterMs) && offlineAfterMs > 0) {
		setTimeout(() => {
			fixture.state.offline = true;
			log({ kind: 'fixture-offline' });
		}, offlineAfterMs);
	}

	await page.waitForEvent('close', { timeout: 0 }).catch(() => undefined);
	log({ kind: 'session-end' });
});
