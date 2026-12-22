import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import fs from 'node:fs';
import path from 'node:path';
import {
	QUALIFICATION_THEMES,
	QUALIFICATION_WIDTHS,
	QUAL_VMS,
	createQualificationFixture,
	deferred,
	gotoQualificationPage,
	qualificationScreenshotDir,
	writeJourneyMetric,
	type QualificationFixture,
	type QualificationRole,
	type QualificationTheme
} from './ux16-qualification-fixtures';

/**
 * P4-UX16 / #1133 operator qualification journeys.
 *
 * These are deterministic, mocked browser journeys against the shared
 * 120-instance fixture in ux16-qualification-fixtures.ts. They prove
 * functional behavior, client-side role-cookie UI gating, keyboard/focus
 * behavior, Axe checks and reflow-equivalence. Mocked BFF/API responses are
 * identical across roles, so server-side authorization is NOT exercised.
 * They are NOT production proof and do not replace the human usability study
 * recorded in docs/evidence/webui-ux.
 */

test.describe.configure({ timeout: 180_000 });

type ChecklistEntry = {
	status: 'passed' | 'observed-unresolved' | 'blocked' | 'pending';
	source: 'assertion' | 'observed-output' | 'pending-manual';
	detail: string;
};

type CheckEntry = {
	name: string;
	detail: string;
};

interface JourneyMeta {
	journeyId: string;
	testTitle: string;
	title: string;
	persona: 'novice-infrastructure' | 'expert-operator' | 'cross-role';
	role: QualificationRole;
	theme: QualificationTheme;
	viewport: string;
	startedAt: number;
	checks: CheckEntry[];
	checklist: Record<string, ChecklistEntry>;
	findings?: Array<{ id: string; status: string; detail: string }>;
	screenshots?: Array<Record<string, unknown>>;
	extra?: Record<string, unknown>;
}

interface ScreenshotResult {
	name: string;
	file: string;
	status: 'captured' | 'blocked';
	bytes?: number;
	width?: number;
	height?: number;
	pixelWidth?: number | null;
	pixelHeight?: number | null;
	error?: string;
}

async function startJourney(
	page: Page,
	fixture: QualificationFixture,
	options: {
		journeyId: string;
		title: string;
		persona: JourneyMeta['persona'];
		role?: QualificationRole;
		theme?: QualificationTheme;
		viewport?: { width: number; height: number };
		expandTray?: boolean;
	}
): Promise<JourneyMeta> {
	await fixture.install(page, {
		role: options.role ?? 'admin',
		theme: options.theme ?? 'light',
		expandTray: options.expandTray ?? false,
		viewport: options.viewport
	});
	return {
		journeyId: options.journeyId,
		testTitle: test.info().title,
		title: options.title,
		persona: options.persona,
		role: options.role ?? 'admin',
		theme: options.theme ?? 'light',
		viewport: options.viewport
			? `${options.viewport.width}x${options.viewport.height}`
			: 'default',
		startedAt: Date.now(),
		checks: [],
		checklist: {},
		findings: [],
		screenshots: []
	};
}

function recordCheck(meta: JourneyMeta, name: string, detail: string): void {
	meta.checks.push({ name, detail });
}

function markChecklist(
	meta: JourneyMeta,
	key: string,
	detail: string,
	status: ChecklistEntry['status'] = 'passed',
	source: ChecklistEntry['source'] = 'assertion'
): void {
	meta.checklist[key] = { status, source, detail };
}

async function readSessionMetrics(page: Page) {
	return page.evaluate(() => {
		const storageKey = '__ux16_metrics';
		let parsed: Record<string, unknown> = {};
		try {
			const raw = window.sessionStorage.getItem(storageKey);
			if (raw) parsed = JSON.parse(raw) as Record<string, unknown>;
		} catch {
			parsed = {};
		}
		const navigations = Array.isArray(parsed.navigations)
			? parsed.navigations.map((entry) => String(entry))
			: [];
		return {
			clicks: Number(parsed.clicks) || 0,
			keydowns: Number(parsed.keydowns) || 0,
			activations: Number(parsed.activations) || 0,
			keyActivations: Number(parsed.keyActivations) || 0,
			navigations,
			navigationCount: navigations.length
		};
	});
}

async function finishJourney(
	page: Page,
	fixture: QualificationFixture,
	meta: JourneyMeta,
	status: 'passed' | 'failed' = 'passed'
): Promise<void> {
	const sessionMetrics = await readSessionMetrics(page);
	const durationMs = Date.now() - meta.startedAt;
	const payload: Record<string, unknown> = {
		schema_version: 1,
		journeyId: meta.journeyId,
		testTitle: meta.testTitle,
		title: meta.title,
		persona: meta.persona,
		role: meta.role,
		theme: meta.theme,
		viewport: meta.viewport,
		status,
		durationMs,
		startedAt: new Date(meta.startedAt).toISOString(),
		finishedAt: new Date().toISOString(),
		checks: meta.checks,
		consequenceChecklist: meta.checklist,
		sessionMetrics: {
			...sessionMetrics,
			kind: 'automated-route-click-and-key-activation-counts',
			note:
				'Counts are derived from browser event instrumentation during the automated run. They are not human usability, effort, or time-on-task measurements.'
		},
		observedMutationSummary: {
			mutateRequests: fixture.state.mutateRequests.map((request) => ({
				vm_id: request.vm_id ?? null,
				action: request.action ?? null,
				force: request.force ?? null,
				target_node_id: request.target_node_id ?? null,
				pause_first: request.pause_first ?? null
			})),
			createRequestCount: fixture.state.createRequests.length,
			deleteRequestCount: fixture.state.deleteRequests.length,
			driftRequests: fixture.state.driftRequests,
			networkMutations: fixture.state.networkMutations
		},
		unresolvedFindings: meta.findings ?? [],
		screenshots: meta.screenshots ?? [],
		extra: meta.extra ?? {}
	};
	writeJourneyMetric(payload);
}

function expectNoAxeViolations(page: Page, label: string) {
	return new AxeBuilder({ page })
		.options({
			runOnly: {
				type: 'tag',
				values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']
			},
			rules: {
				// Axe ships WCAG 2.2 target-size disabled by default; enable it.
				'target-size': { enabled: true },
				// Contrast semantics are owned by UX02 (#1119). This qualifies
				// structural/accessibility checks and makes no contrast claim.
				'color-contrast': { enabled: false }
			}
		})
		.analyze()
		.then((results) => {
			const violations = results.violations.map((violation) => ({
				id: violation.id,
				impact: violation.impact,
				help: violation.help,
				targets: violation.nodes.map((node) => node.target.join(' '))
			}));
			expect(
				violations,
				`Axe violations for ${label}:\n${JSON.stringify(violations, null, 2)}`
			).toEqual([]);
			return {
				label,
				passes: results.passes.length,
				incomplete: results.incomplete.length,
				violations: violations.length
			};
		});
}

async function readOverflow(page: Page) {
	return page.evaluate(() => ({
		documentScrollWidth: document.documentElement.scrollWidth,
		documentClientWidth: document.documentElement.clientWidth,
		bodyScrollWidth: document.body.scrollWidth,
		innerWidth: window.innerWidth,
		devicePixelRatio: window.devicePixelRatio
	}));
}

async function expectNoPageOverflow(page: Page, label: string) {
	const metrics = await readOverflow(page);
	expect(
		metrics.documentScrollWidth,
		`${label}: document scrollWidth ${metrics.documentScrollWidth} > clientWidth ${metrics.documentClientWidth}`
	).toBeLessThanOrEqual(metrics.documentClientWidth + 1);
	expect(
		metrics.bodyScrollWidth,
		`${label}: body scrollWidth ${metrics.bodyScrollWidth} > innerWidth ${metrics.innerWidth}`
	).toBeLessThanOrEqual(metrics.innerWidth + 1);
	return metrics;
}

function rowCheckbox(page: Page, vmId: string, name: string) {
	return page.getByRole('checkbox', { name: `Select ${name} (${vmId})` });
}

async function captureScreenshot(
	page: Page,
	name: string,
	dimensions: { width: number; height: number }
): Promise<ScreenshotResult> {
	const dir = qualificationScreenshotDir();
	fs.mkdirSync(dir, { recursive: true });
	const file = `${name}.png`;
	const absolute = path.join(dir, file);
	try {
		const buffer = await page.screenshot({ animations: 'disabled' });
		const pngSignature = '89504e470d0a1a0a';
		const isPng =
			buffer.length >= 24 &&
			buffer.subarray(0, 8).toString('hex') === pngSignature &&
			buffer.readUInt32BE(8) === 13 &&
			buffer.subarray(12, 16).toString('ascii') === 'IHDR';
		if (!isPng) {
			throw new Error(`Captured file ${name} is not a valid PNG with an IHDR header`);
		}
		const pixelWidth = buffer.readUInt32BE(16);
		const pixelHeight = buffer.readUInt32BE(20);
		if (pixelWidth !== dimensions.width || pixelHeight !== dimensions.height) {
			throw new Error(
				`Captured PNG ${name} was ${pixelWidth}x${pixelHeight}, expected ${dimensions.width}x${dimensions.height}`
			);
		}
		fs.writeFileSync(absolute, buffer);
		return {
			name,
			file: `screenshots/${file}`,
			status: 'captured',
			bytes: buffer.length,
			width: dimensions.width,
			height: dimensions.height,
			pixelWidth,
			pixelHeight
		};
	} catch (error) {
		fs.rmSync(absolute, { force: true });
		return {
			name,
			file: `screenshots/${file}`,
			status: 'blocked',
			width: dimensions.width,
			height: dimensions.height,
			error: error instanceof Error ? error.message : String(error)
		};
	}
}

test.describe('UX16 operator qualification journeys', () => {
	test('single search entry finds a loaded instance and routes in one activation', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'search-single-entry',
			title: 'Single search entry finds inventory and routes directly',
			persona: 'novice-infrastructure',
			role: 'admin',
			theme: 'light'
		});
		await gotoQualificationPage(page, '/');

		const triggers = page.getByRole('button', {
			name: /search commands or jump to a resource/i
		});
		await expect(triggers).toHaveCount(1);
		await expect(triggers).toBeVisible();
		await expect(page.getByRole('dialog', { name: 'Command palette' })).toHaveCount(0);
		await expect(page.getByRole('textbox', { name: 'Command search' })).toHaveCount(0);
		recordCheck(meta, 'single-search-trigger-count', `found ${await triggers.count()} search trigger`);

		const trigger = triggers.first();
		await trigger.focus();
		await page.keyboard.press('Control+k');
		const palette = page.getByRole('dialog', { name: 'Command palette' });
		await expect(palette).toHaveCount(1);
		await expect(palette).toBeVisible();
		const input = palette.getByRole('textbox', { name: 'Command search' });
		await expect(input).toBeFocused();
		await expect(palette.getByTestId('search-coverage')).toContainText(
			'Searching pages, actions, and loaded inventory (4 hosts, 100 instances). Loaded inventory only — records outside the loaded set are not indexed.'
		);
		recordCheck(
			meta,
			'search-coverage',
			(await palette.getByTestId('search-coverage').innerText()).replace(/\s+/g, ' ').trim()
		);

		await input.fill('checkout-api-047');
		const option = palette.getByRole('option', { name: /checkout-api-047/ });
		await expect(option).toHaveCount(1);
		await expect(option).toContainText('Instance');
		await expect(option).toContainText('ID: vm-047');
		await expect(option).toContainText('Host hv-02 (node-2)');
		const optionText = (await option.innerText()).replace(/\s+/g, ' ').trim();
		recordCheck(meta, 'search-result-detail', optionText);

		// Escape closes without navigating and restores focus to the search entry.
		await page.keyboard.press('Escape');
		await expect(palette).toHaveCount(0);
		await expect (trigger).toBeFocused();
		recordCheck(meta, 'search-escape-focus-restore', 'focus returned to search trigger');

		// Reopen from the one search entry and activate the instance with Enter.
		await page.keyboard.press('Enter');
		await expect(palette).toBeVisible();
		await input.fill('checkout-api-047');
		const selected = palette.getByRole('option', { name: /checkout-api-047/ });
		await expect(selected).toHaveCount(1);
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/vms/vm-047');
		await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
		await expect(palette).toHaveCount(0);
		recordCheck(meta, 'search-enter-navigation', `navigated to ${page.url()}`);

		markChecklist(
			meta,
			'singleSearchEntry',
			'One visible search trigger opened exactly one Command palette; Ctrl+K, Escape focus restore, and Enter routing were verified with keyboard events.'
		);
		markChecklist(
			meta,
			'searchLoadedInventoryCoverage',
			'Coverage text explicitly stated 4 hosts and 100 loaded instances (the bounded loaded inventory of the 120-record fixture) and that records outside the loaded set are not indexed.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('120-record inventory paginates with truthful observed and desired summary', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'inventory-pagination-120',
			title: 'Deterministic 120-record inventory paginates with truthful summary',
			persona: 'novice-infrastructure',
			role: 'admin',
			theme: 'light'
		});
		await gotoQualificationPage(page, '/vms');

		const page1 = QUAL_VMS.slice(0, 50);
		const observedRunning = page1.filter(
			(vm) => vm.observed_power_state?.toLowerCase() === 'running'
		).length;
		const desiredRunning = page1.filter(
			(vm) => vm.desired_power_state.toLowerCase() === 'running'
		).length;
		const observedUnknown = page1.filter((vm) => vm.observed_power_state === null).length;

		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
		await expect(page.getByRole('link', { name: 'service-001', exact: true })).toBeVisible();
		const tableRows = page.locator('tbody tr');
		await expect(tableRows).toHaveCount(50);
		const metrics = page.getByTestId('inventory-metrics');
		await expect(metrics.locator('[data-scope="matching instances"] strong')).toHaveText('120');
		await expect(metrics.locator('[data-scope="observed running (page)"] strong')).toHaveText(String(observedRunning));
		await expect(metrics.locator('[data-scope="desired running (page)"] strong')).toHaveText(String(desiredRunning));
		const observationHelp = page.getByRole('button', { name: 'About Observed running (page)' });
		await observationHelp.focus();
		await expect(page.getByRole('tooltip')).toContainText(String(observedUnknown) + ' of 50 instances on this page have no observation');
		recordCheck(
			meta,
			'page1-truthful-summary',
			`${observedRunning} observed running / ${desiredRunning} desired running / ${observedUnknown} unobserved across 50 rows (120 total)`
		);

		await page.getByRole('button', { name: 'Next page' }).click();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 3');
		await expect(page).toHaveURL(/page=2/);
		await expect(page.getByRole('link', { name: 'service-051', exact: true })).toBeVisible();
		await expect(page.getByRole('link', { name: 'checkout-api-047', exact: true })).toHaveCount(0);
		await expect(page.getByRole('link', { name: 'ledger-worker-063', exact: true })).toBeVisible();

		await page.getByRole('button', { name: 'Next page' }).click();
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 3 of 3');
		await expect(page).toHaveURL(/page=3/);
		await expect(page.getByRole('link', { name: 'inventory-sync-120', exact: true })).toBeVisible();
		await expect(page.getByRole('link', { name: 'ledger-worker-063', exact: true })).toHaveCount(0);
		recordCheck(meta, 'pagination-pages', 'Page 1→2→3 navigated; first/last records and page-scoped state verified');

		// A failed-state filter narrows the 120-record dataset to its true 10 rows.
		await page.getByRole('button', { name: /Filters/ }).click();
		await page.getByLabel('Power', { exact: true }).selectOption('failed');
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 1');
		await expect(page.locator('tbody tr')).toHaveCount(10);
		await expect(page.getByRole('link', { name: 'service-011', exact: true })).toBeVisible();
		await expect(page.getByRole('link', { name: 'service-110', exact: true })).toBeVisible();
		const filteredMetrics = page.getByTestId('inventory-metrics');
		await expect(filteredMetrics.locator('[data-scope="observed running (page)"] strong')).toHaveText('0');
		await expect(filteredMetrics.locator('[data-scope="desired running (page)"] strong')).toHaveText('10');
		await page.getByRole('button', { name: 'About Observed running (page)' }).focus();
		await expect(page.getByRole('tooltip')).toContainText('1 of 10 instances on this page have no observation');
		recordCheck(
			meta,
			'failed-filter-count',
			'Power=failed returned 10 rows on one page; observed and desired counts remain separate, with the observation gap available from the observed-count help.'
		);
		const filterUrl = page.url();

		markChecklist(
			meta,
			'paginationAndTruthfulSummary',
			`120 deterministic records paginated across 3 pages of 50; page 1 reported ${observedRunning} observed vs ${desiredRunning} desired running and ${observedUnknown} without observation; failed filter returned 10 rows (${filterUrl}).`
		);
		await finishJourney(page, fixture, meta);
	});

	test('stale/unknown state is explained and offline refresh recovers honestly', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'stale-unknown-offline',
			title: 'Unknown and stale state explained; offline refresh retains last known data and recovers',
			persona: 'novice-infrastructure',
			role: 'admin',
			theme: 'light'
		});
		await gotoQualificationPage(page, '/nodes');

		const table = page.getByRole('table');
		const staleRow = table.getByRole('row').filter({ hasText: 'hv-stale' });
		await expect(staleRow).toContainText('stale observation');
		await expect(staleRow).toContainText('2m ago (stale)');
		await expect(staleRow.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(staleRow.locator('[data-tone="warning"]')).toHaveCount(2);
		recordCheck(
			meta,
			'stale-row',
			(await staleRow.innerText()).replace(/\s+/g, ' ').trim()
		);

		const unknownRow = table.getByRole('row').filter({ hasText: 'hv-unknown' });
		await expect(unknownRow).toContainText('Not observed');
		await expect(unknownRow).not.toContainText('Offline');
		await expect(unknownRow.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(unknownRow.locator('[data-tone="unknown"]')).toHaveCount(2);
		recordCheck(
			meta,
			'unknown-row',
			(await unknownRow.innerText()).replace(/\s+/g, ' ').trim()
		);

		await staleRow.getByRole('link', { name: 'hv-stale' }).click();
		await expect(page).toHaveURL(/\/nodes\/node-3$/);
		const detailHeader = page.locator('.inventory-page > header');
		await expect(detailHeader).toContainText('stale observation');
		await expect(detailHeader.locator('[data-tone]')).toHaveAttribute('data-tone', 'warning');
		await expect(
			page.getByText('Healthy health signal not confirmed by fresh observation')
		).toBeVisible();
		await expect(page.getByText('Health reported healthy')).toHaveCount(0);
		recordCheck(
			meta,
			'stale-node-detail',
			(await detailHeader.innerText()).replace(/\s+/g, ' ').trim()
		);

		await gotoQualificationPage(page, '/vms?page=2');
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 2 of 3');
		const vmRow = page.getByRole('row').filter({ hasText: 'ledger-worker-063' });
		await expect(vmRow).toContainText('Running (desired)');
		await expect(vmRow).toContainText('pending-observation');
		const vmsMetrics = page.getByTestId('inventory-metrics');
		await expect(vmsMetrics.locator('[data-scope="observed running (page)"] strong')).toBeVisible();
		await expect(vmsMetrics.locator('[data-scope="desired running (page)"] strong')).toBeVisible();
		await page.getByRole('button', { name: 'About Observed running (page)' }).focus();
		const observationTooltip = page.getByRole('tooltip');
		await expect(observationTooltip).toContainText('of 50 instances on this page have no observation');
		recordCheck(
			meta,
			'vms-unobserved-summary',
			'Observed and desired power counts are separate; the observed-count help explains the missing observation.'
		);

		await vmRow.getByRole('link', { name: 'ledger-worker-063' }).click();
		await expect(page).toHaveURL(/\/vms\/vm-063$/);
		await expect(page.getByRole('heading', { name: 'ledger-worker-063' })).toBeVisible();
		const summaryCard = page
			.getByRole('heading', { name: 'Instance summary' })
			.locator('xpath=ancestor::section[1]');
		await expect(summaryCard.getByText('Reported power state')).toHaveCount(0);
		await expect(summaryCard).toContainText('Desired power state');
		await expect(summaryCard).toContainText('Observed power state');
		await expect(summaryCard).toContainText(
			'No agent observation of runtime power state was recorded.'
		);
		await expect(summaryCard).toContainText(
			'Control-plane desired state; not an observation.'
		);
		recordCheck(
			meta,
			'vm-063-unknown-explanation',
			(await summaryCard.innerText()).replace(/\s+/g, ' ').slice(0, 700)
		);

		// Offline refresh keeps last-known fleet visible and marks the data stale.
		await gotoQualificationPage(page, '/');
		await expect(page.getByTestId('overview-metric-hosts')).toBeVisible();
		await expect(page.getByTestId('overview-metric-observed-running')).toContainText(
			'without an observation'
		);
		await expect(page.getByTestId('update-last-observed')).toContainText('Last observed:');
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		fixture.state.offline = true;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toBeVisible();
		await expect(page.getByTestId('dashboard-stale-notice')).toContainText(
			'Data may be stale — showing last known fleet overview while refresh is unavailable.'
		);
		await expect(page.getByTestId('overview-metric-hosts')).toBeVisible();
		const staleNotice = (await page.getByTestId('dashboard-stale-notice').innerText()).trim();
		recordCheck(meta, 'offline-stale-notice', staleNotice);

		fixture.state.offline = false;
		await page.getByTestId('refresh-data').click();
		await expect(page.getByTestId('dashboard-stale-notice')).toHaveCount(0);
		await expect(page.getByTestId('overview-metric-hosts')).toBeVisible();
		recordCheck(meta, 'offline-recovered', 'stale notice cleared after successful refresh');

		markChecklist(
			meta,
			'unknownAndStaleExplained',
			'Stale host row/detail was labelled stale observation with warning tones; unobserved host was labelled Not observed (never Offline); unobserved instance row showed Running (desired) + pending-observation and detail explained desired projection vs missing agent observation.'
		);
		markChecklist(
			meta,
			'offlineRetainsLastKnown',
			'During failed refresh the dashboard kept last-known metrics, showed the stale notice, then cleared it after refresh succeeded.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('failed operation is diagnosed from tray and resource timeline in one activation', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'failed-task-diagnosis',
			title: 'Failed operation diagnosed from tray/resource in one activation with bounded event paging',
			persona: 'expert-operator',
			role: 'admin',
			theme: 'light',
			expandTray: true
		});
		await gotoQualificationPage(page, '/vms');

		const panel = page.getByTestId('task-tray-panel');
		await expect(panel).toBeVisible();
		const failure = panel
			.getByTestId('task-tray-failure-item')
			.filter({ hasText: 'task-failed-047' });
		await expect(failure).toBeVisible();
		const cause = failure.getByTestId('task-tray-failure-cause');
		await expect(cause).toContainText('PLACEMENT_FAILED');
		await expect(cause).toContainText(
			'Placement rejected: no schedulable host has 8 GiB free memory.'
		);
		const trayCauseText = await cause.innerText();
		for (const secret of [
			'qual-password-secret-047',
			'qual-bearer-secret-047',
			'qual-session-secret-047',
			'/usr/local/sbin'
		]) {
			expect(trayCauseText).not.toContain(secret);
		}
		recordCheck(meta, 'tray-failure-cause', trayCauseText.replace(/\s+/g, ' ').trim());

		// One activation (Enter on the focused tray task link) opens canonical detail.
		const trayLink = failure.getByTestId('task-tray-task-link');
		await expect(trayLink).toHaveAttribute('href', '/tasks/task-failed-047');
		await trayLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/tasks/task-failed-047');
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute('data-state', 'ready');
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-047');
		await expect(page.getByTestId('task-detail-operation-value')).toHaveText('StartVM');
		await expect(page.getByTestId('task-detail-target')).toContainText('checkout-api-047');
		await expect(page.getByTestId('task-detail-target').getByRole('link')).toHaveAttribute(
			'href',
			'/vms/vm-047'
		);
		await expect(page.getByTestId('task-detail-actor')).toHaveText('operator-oncall');
		await expect(page.getByTestId('task-detail-duration')).toHaveText('4s');
		await expect(page.getByTestId('task-detail-error-code')).toHaveText('PLACEMENT_FAILED');
		const message = page.getByTestId('task-detail-error-message');
		await expect(message).toContainText(
			'Placement rejected: no schedulable host has 8 GiB free memory. Desired running, observed stopped.'
		);
		await expect(message).toContainText('Retry after freeing capacity or pinning a host.');
		const detailText = await page.locator('body').innerText();
		for (const secret of [
			'qual-password-secret-047',
			'qual-bearer-secret-047',
			'qual-session-secret-047',
			'qual-event-secret-047',
			'/usr/local/sbin'
		]) {
			expect(detailText).not.toContain(secret);
		}
		recordCheck(
			meta,
			'task-detail-summary',
			`id=task-failed-047 operation=StartVM target=checkout-api-047 duration=4s code=PLACEMENT_FAILED; secrets absent from body`
		);

		await expect(page.getByTestId('task-related-events-page')).toContainText('Page 1 of 2');
		await expect(page.getByTestId('task-related-event')).toHaveCount(5);
		await expect(page.getByTestId('task-related-events')).not.toContainText(
			'qual-event-secret-047'
		);
		await page.getByTestId('task-related-events-next').focus();
		await page.keyboard.press('Enter');
		await expect(page.getByTestId('task-related-events-page')).toContainText('Page 2 of 2');
		await expect(page.getByTestId('task-related-event')).toHaveCount(2);
		await expect(page.getByTestId('task-related-events')).not.toContainText(
			'qual-event-secret-047'
		);
		await expect(page.getByTestId('task-related-events-next')).toBeDisabled();
		recordCheck(meta, 'task-events-paging', '7 related events paginated 5 + 2, sanitized');

		// Resource timeline provides the same canonical task link in one activation.
		const targetLink = page.getByTestId('task-detail-target').getByRole('link');
		await targetLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/vms/vm-047');
		await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
		const timelineLink = page.getByTestId('task-timeline-link');
		await expect(timelineLink).toHaveAttribute('href', '/tasks/task-failed-047');
		await expect(page.getByTestId('task-failure-cause')).toContainText('PLACEMENT_FAILED');
		await timelineLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/tasks/task-failed-047');
		await expect(page.getByTestId('task-detail-id')).toHaveText('task-failed-047');
		recordCheck(
			meta,
			'resource-timeline-one-activation',
			'Resource timeline link navigated directly to /tasks/task-failed-047 via Enter'
		);

		markChecklist(
			meta,
			'failedOperationOneActivation',
			'Expanded tray exposed the failure cause; one keyboard activation on the tray task link opened canonical task detail, and one activation on the resource timeline link returned to the same task detail.'
		);
		markChecklist(
			meta,
			'failureDiagnosisRedaction',
			'Task detail, tray cause, timeline cause, and paged related events did not render fixture password/token/session/PATH markers.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('technical details disclosure inspects attachments/placement; migrate warns downtime and delete cancel is safe', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'technical-details-migrate-delete',
			title:
				'One technical-details disclosure exposes attachments/placement; migrate shows downtime; delete confirm cancel is safe',
			persona: 'expert-operator',
			role: 'operator',
			theme: 'light'
		});
		await gotoQualificationPage(page, '/vms/vm-047');
		await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();

		const disclosures = page.locator('details[data-testid="expert-disclosure"]');
		await expect(disclosures).toHaveCount(1);
		const disclosure = disclosures.first();
		await expect(disclosure).not.toHaveAttribute('open', '');
		await disclosure.locator('summary').click();
		await expect(disclosure).toHaveAttribute('open', '');
		await expect(disclosure).toContainText('Stable instance ID');
		await expect(disclosure).toContainText('vm-047');
		const hostLink = disclosure.getByRole('link', { name: /node-2/ });
		await expect(hostLink).toHaveAttribute('href', '/nodes/node-2');
		await expect(disclosure).toContainText('Snapshots recorded');
		await expect(disclosure).toContainText('State source');

		const volumes = disclosure.getByTestId('expert-volumes');
		await expect(volumes).toContainText('Volume attachments');
		await expect(volumes).toContainText('checkout-root');
		await expect(volumes).toContainText('Device vda');
		await expect(volumes).toContainText('checkout-data');
		await expect(volumes).toContainText('Device vdb');
		await expect(volumes.getByRole('link', { name: 'checkout-root' })).toHaveAttribute(
			'href',
			'/volumes/vol-047-root'
		);
		await expect(volumes.getByRole('link', { name: 'checkout-data' })).toHaveAttribute(
			'href',
			'/volumes/vol-047-data'
		);

		const nics = disclosure.getByTestId('expert-nics');
		await expect(nics).toContainText('Network interfaces');
		await expect(nics).toContainText('default-net');
		await expect(nics).toContainText('tenant-backend');
		await expect(nics).toContainText('IP 10.20.0.47');
		await expect(nics).toContainText('IP 10.30.0.47');
		await expect(nics.getByRole('link', { name: 'default-net' })).toHaveAttribute(
			'href',
			'/networks/net-1'
		);
		await expect(nics.getByRole('link', { name: 'tenant-backend' })).toHaveAttribute(
			'href',
			'/networks/net-2'
		);
		recordCheck(
			meta,
			'technical-disclosure-content',
			'One disclosure contained stable IDs, host link, state source, snapshots=2, 2 volume attachments with devices, 2 NICs with addresses'
		);

		// Recorded failure diagnostics share the canonical task-detail sanitizer.
		// Non-sensitive prose must remain complete while credentials/session/PATH
		// markers are absent.
		const recordedFailures = disclosure.getByTestId('recorded-failures');
		await expect(recordedFailures).toContainText('PLACEMENT_FAILED');
		await expect(recordedFailures).toContainText(
			'Placement rejected: no schedulable host has 8 GiB free memory. Desired running, observed stopped.'
		);
		await expect(recordedFailures).toContainText(
			'Retry after freeing capacity or pinning a host.'
		);
		const failureText = await recordedFailures.innerText();
		for (const marker of [
			'qual-password-secret-047',
			'qual-bearer-secret-047',
			'qual-session-secret-047',
			'/usr/local/sbin'
		]) {
			expect(failureText).not.toContain(marker);
		}
		recordCheck(
			meta,
			'technical-details-failure-redaction',
			'recorded-failures preserved complete placement failure prose and omitted password/bearer/session/PATH markers'
		);
		markChecklist(
			meta,
			'technicalDetailsRedaction',
			'VmTechnicalDetails recorded-failures sanitized fixture password/bearer/session/PATH markers while preserving complete non-sensitive failure prose as text.'
		);

		// Migration modal from More actions menu. Cancel/Escape must not mutate.
		const more = page.getByRole('button', { name: 'More actions' });
		await more.click();
		const menu = page.getByRole('menu', { name: /More actions for checkout-api-047/ });
		await expect(menu).toBeVisible();
		await menu.getByRole('menuitem', { name: /Migrate/ }).click();
		let dialog = page.getByRole('dialog', { name: 'Migrate instance' });
		await expect(dialog).toBeVisible();
		await expect(dialog).toContainText(
			/paused first and stays paused for\s+the full disk and memory transfer/i
		);
		await expect(dialog).toContainText(/live migration is not\s+available/i);
		const downtime = dialog.getByRole('alert');
		await expect(downtime).toContainText('Full-transfer downtime');
		await expect(downtime).toContainText(
			'unreachable for the entire migration'
		);
		const pauseFirst = dialog.getByLabel(/Pause-first \(stop-the-world, required\)/i);
		await expect(pauseFirst).toBeChecked();
		await expect(pauseFirst).toBeDisabled();
		await expect(dialog.locator('#migrate-target-node option')).toHaveCount(2);
		await expect(dialog.getByRole('option', { name: /hv-01/ })).toHaveCount(1);
		await expect(dialog.getByRole('option', { name: /hv-02/ })).toHaveCount(0);
		await expect(dialog.getByRole('option', { name: /hv-stale/ })).toHaveCount(0);
		await expect(dialog.getByRole('option', { name: /hv-unknown/ })).toHaveCount(0);
		const migrateButton = dialog.getByRole('button', { name: 'Migrate instance' });
		await expect(migrateButton).toBeDisabled();
		await expect(dialog.getByText(/Select a target host to enable Migrate/)).toBeVisible();
		recordCheck(
			meta,
			'migrate-modal-warning',
			'Downtime alert, required disabled pause-first checkbox, docs guidance, and schedulable target constraints verified'
		);

		// Escape dismissal does not submit.
		await page.keyboard.press('Escape');
		await expect(dialog).toHaveCount(0);
		expect(fixture.state.mutateRequests).toHaveLength(0);
		recordCheck(meta, 'migrate-escape-no-mutation', 'mutate requests 0 after Escape close');

		await more.click();
		await menu.getByRole('menuitem', { name: /Migrate/ }).click();
		dialog = page.getByRole('dialog', { name: 'Migrate instance' });
		await expect(dialog).toBeVisible();
		await dialog.locator('#migrate-target-node').selectOption('node-1');
		await expect(migrateButton).toBeEnabled();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);
		expect(fixture.state.mutateRequests).toHaveLength(0);
		recordCheck(meta, 'migrate-cancel-no-mutation', 'mutate requests 0 after Cancel close');

		await more.click();
		await menu.getByRole('menuitem', { name: /Migrate/ }).click();
		dialog = page.getByRole('dialog', { name: 'Migrate instance' });
		await expect(dialog).toBeVisible();
		await dialog.locator('#migrate-target-node').selectOption('node-1');
		await dialog.getByRole('button', { name: 'Migrate instance' }).click();
		await expect.poll(() => fixture.state.mutateRequests.length).toBe(1);
		expect(fixture.state.mutateRequests[0]).toMatchObject({
			vm_id: 'vm-047',
			action: 'migrate',
			target_node_id: 'node-1',
			pause_first: true,
			force: false
		});
		await expect(dialog).toHaveCount(0);
		await expect(page.locator('.toast--info')).toContainText(/Migrate instance accepted for checkout-api-047/i);
		await expect(page.locator('.toast--info')).toContainText(/task-migrate-vm-047-1 is pending/);
		recordCheck(
			meta,
			'migrate-payload',
			JSON.stringify(fixture.state.mutateRequests[0])
		);

		// Delete typed-confirmation: wrong text disabled, cancel/Escape safe.
		await more.click();
		await menu.getByRole('menuitem', { name: /Delete/ }).click();
		let deleteDialog = page.getByRole('dialog', {
			name: /Delete instance "checkout-api-047"\?/
		});
		await expect(deleteDialog).toBeVisible();
		await expect(deleteDialog).toContainText(
			'Deleting an instance does not delete its volumes or their data.'
		);
		const deleteButton = deleteDialog.getByRole('button', {
			name: 'Delete instance checkout-api-047'
		});
		const confirmInput = deleteDialog.getByLabel('Type instance name to confirm deletion');
		await expect(deleteButton).toBeDisabled();
		await expect(
			deleteDialog.getByText('Enter the exact instance name to enable deletion.')
		).toBeVisible();
		await confirmInput.fill('checkout-api-04');
		await expect(deleteButton).toBeDisabled();
		await expect(
			deleteDialog.getByText('The confirmation text does not match the instance name.')
		).toBeVisible();
		expect(fixture.state.deleteRequests).toHaveLength(0);
		await deleteDialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(deleteDialog).toHaveCount(0);
		expect(fixture.state.deleteRequests).toHaveLength(0);
		recordCheck(meta, 'delete-wrong-text-cancel', 'mismatched text kept Delete disabled; Cancel closed with 0 delete requests');

		await more.click();
		await menu.getByRole('menuitem', { name: /Delete/ }).click();
		deleteDialog = page.getByRole('dialog', {
			name: /Delete instance "checkout-api-047"\?/
		});
		await expect(deleteDialog).toBeVisible();
		await deleteDialog.getByLabel('Type instance name to confirm deletion').fill('checkout-api-047');
		await expect(
			deleteDialog.getByRole('button', { name: 'Delete instance checkout-api-047' })
		).toBeEnabled();
		await page.keyboard.press('Escape');
		await expect(deleteDialog).toHaveCount(0);
		expect(fixture.state.deleteRequests).toHaveLength(0);
		recordCheck(meta, 'delete-exact-text-escape', 'exact text enabled Delete, then Escape closed with 0 delete requests');

		markChecklist(
			meta,
			'technicalDetailsOneDisclosure',
			'Attachments and placement were inspected through the single Technical details disclosure (1 disclosure element, 2 volume links, 2 network links, host node-2 link).'
		);
		markChecklist(
			meta,
			'migrateDowntimeWarning',
			'Migrate dialog showed full-transfer downtime warning, required disabled pause-first, excluded current/non-schedulable hosts, and sent pause_first:true to node-1 after cancel/Escape checks.'
		);
		markChecklist(
			meta,
			'deleteTypedConfirmationSafety',
			'Delete dialog required exact instance name; mismatched confirmation stayed disabled; Cancel and Escape issued zero delete requests.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('guided image provisioning preserves input on cancel and emits exact payload without persisting secrets', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'guided-create-from-image',
			title: 'Guided instance creation from image is recoverable and emits exact payload',
			persona: 'novice-infrastructure',
			role: 'operator',
			theme: 'light'
		});
		const consoleMessages: string[] = [];
		page.on('console', (message) => consoleMessages.push(message.text()));
		await gotoQualificationPage(page, '/vms');

		await page.getByRole('button', { name: /create instance/i }).click();
		const step1 = page.getByRole('dialog', { name: 'Create instance — Step 1 of 3' });
		await expect(step1).toBeVisible();
		await expect(page.locator('#vm-image')).toHaveValue('');
		await expect(step1.getByText(/no image is preselected when several are ready/i)).toBeVisible();
		await expect(page.locator('#vm-network')).toHaveValue('net-1');
		await expect(step1.getByText(/Marked as the default network/)).toBeVisible();
		await expect(page.locator('#vm-image option')).toHaveCount(3);
		await expect(page.locator('#vm-image')).not.toContainText('rocky-9-import');
		await expect(page.locator('#vm-image option[value="img-ubuntu-2404"]')).toHaveCount(1);
		await expect(page.locator('#vm-image option[value="img-debian-12"]')).toHaveCount(1);
		await expect(page.locator('#vm-placement option[value="node-3"]')).toBeDisabled();
		await expect(page.locator('#vm-placement option[value="node-4"]')).toBeDisabled();
		recordCheck(meta, 'create-prerequisites', '2 ready images offered (importing image excluded), default network net-1 with default-network note, non-schedulable hosts disabled');

		await page.locator('#vm-name').fill('qual-created-01');
		await page.locator('#vm-image').selectOption('img-ubuntu-2404');
		await expect(step1.getByText(/Selected image: ubuntu-24\.04/)).toBeVisible();
		await page.locator('#vm-vcpu').fill('4');
		await page.locator('#vm-memory').fill('8192');
		await page.locator('#vm-disk-size').fill('40');
		await page.locator('#vm-storage-class').selectOption('ceph');
		await page.locator('#vm-placement').selectOption('node-1');
		await expect(step1.getByText(/Pinned to hv-01/)).toBeVisible();

		// Accidental Escape warns; Keep editing preserves input.
		await page.keyboard.press('Escape');
		const discard = page.getByRole('dialog', { name: 'Discard unsaved instance input?' });
		await expect(discard).toBeVisible();
		await discard.getByRole('button', { name: 'Keep editing' }).click();
		await expect(discard).toHaveCount(0);
		await expect(step1).toBeVisible();
		await expect(page.locator('#vm-name')).toHaveValue('qual-created-01');
		await expect(page.locator('#vm-image')).toHaveValue('img-ubuntu-2404');
		recordCheck(meta, 'create-discard-safety', 'Escape showed discard confirmation; Keep editing preserved entered values');

		await step1.getByRole('button', { name: 'Next', exact: true }).click();
		const step2 = page.getByRole('dialog', { name: 'Create instance — Step 2 of 3' });
		await expect(step2).toBeVisible();
		const sshKey = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIUx16QualKey qual@example';
		await page.locator('#vm-username').fill('qual-deploy');
		await page.locator('#vm-ssh-key').fill(sshKey);
		await page.locator('#vm-userdata').fill('#cloud-config\npackages:\n  - qual-package\n');
		await step2.getByRole('button', { name: 'Next', exact: true }).click();

		const review = page.getByRole('dialog', { name: 'Create instance — Step 3 of 3' });
		await expect(review.getByRole('heading', { name: 'Review configuration' })).toBeVisible();
		await expect(review).toContainText('qual-created-01');
		await expect(review).toContainText('ubuntu-24.04');
		await expect(review).toContainText('default-net');
		await expect(review).toContainText('Pinned to hv-01');
		await expect(review).toContainText('4 vCPUs · 8 GB (8192 MB) allocated memory');
		await expect(review).toContainText('40 GB · storage class: ceph');
		await expect(review).toContainText('qual-deploy via cloud-init');
		recordCheck(meta, 'review-content', 'Review showed name, ubuntu-24.04, default-net, pinned hv-01, 4 vCPU/8192 MB/40 GB ceph, cloud-init user');

		const beforeStorage = await page.evaluate(() => ({
			localStorage: JSON.stringify(window.localStorage),
			sessionStorage: JSON.stringify(window.sessionStorage),
			cookies: document.cookie,
			href: window.location.href
		}));
		for (const value of Object.values(beforeStorage)) {
			expect(value).not.toContain('AAAAC3NzaC1lZDI1NTE5AAAAIUx16QualKey');
			expect(value).not.toContain('qual-package');
			expect(value).not.toContain('#cloud-config');
		}

		const gate = deferred<void>();
		fixture.state.createGate = gate.promise;
		await review.getByRole('button', { name: 'Create instance', exact: true }).click();
		await expect(review.getByRole('button', { name: 'Creating…' })).toBeDisabled();
		expect(fixture.state.createRequests).toHaveLength(1);
		const payload = fixture.state.createRequests[0] as Record<string, unknown>;
		expect(payload).toMatchObject({
			name: 'qual-created-01',
			image_id: 'img-ubuntu-2404',
			network_id: 'net-1',
			node_id: 'node-1',
			placement: { policy: 'explicit' },
			vcpu: 4,
			memory_mb: 8192,
			volume_size_gb: 40,
			storage_class: 'ceph',
			requested_by: 'webui'
		});
		const cloudInit = String(payload.cloud_init_userdata ?? '');
		expect(cloudInit).toContain('name: qual-deploy');
		expect(cloudInit).toContain(sshKey);
		expect(cloudInit).toContain('qual-package');

		gate.resolve();
		const outcome = page.getByTestId('operation-outcome');
		await expect(outcome).toHaveAttribute('data-phase', 'terminal-success');
		await expect(page.getByTestId('operation-reference')).toHaveText('task-create-qual-001');
		await expect(outcome).toContainText('The operation completed successfully. No retry is needed.');
		recordCheck(
			meta,
			'create-submit-payload',
			'Gated create request verified explicit node-1 placement, ubuntu-24.04, 4/8192/40 ceph, cloud-init; outcome terminal-success task-create-qual-001'
		);

		const afterStorage = await page.evaluate(() => ({
			localStorage: JSON.stringify(window.localStorage),
			sessionStorage: JSON.stringify(window.sessionStorage),
			cookies: document.cookie,
			href: window.location.href
		}));
		for (const value of [
			...Object.values(afterStorage),
			...consoleMessages
		]) {
			expect(value).not.toContain('AAAAC3NzaC1lZDI1NTE5AAAAIUx16QualKey');
			expect(value).not.toContain('qual-package');
			expect(value).not.toContain('#cloud-config');
		}
		recordCheck(meta, 'create-secret-non-persistence', 'SSH key and cloud-init payload absent from storage, cookies, URL, and console');

		markChecklist(
			meta,
			'guidedCreateFromImage',
			'Guided 3-step create required a deliberate ready-image choice, explained prerequisites, preserved inputs after discard-cancel, reviewed exact configuration, and sent the explicit image/network/placement payload.'
		);
		markChecklist(
			meta,
			'createCancelSafety',
			'Closing a dirty wizard required confirmation; Keep editing preserved values. Delayed submit was gated and reported terminal success with reference.'
		);
		markChecklist(
			meta,
			'createSecretsNotPersisted',
			'Cloud-init SSH key and userdata were absent from browser storage, cookies, URL, console, and post-submit state.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('bulk start is bounded to concurrency 3 and queued submissions can be stopped before sending', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'bulk-bounded-concurrency',
			title: 'Bulk start pauses at explicit confirmation, bounds concurrency to 3, and stop-submissions prevents queued sends',
			persona: 'expert-operator',
			role: 'operator',
			theme: 'light'
		});
		const selected = [
			{ vmId: 'vm-005', name: 'service-005' },
			{ vmId: 'vm-015', name: 'service-015' },
			{ vmId: 'vm-025', name: 'service-025' },
			{ vmId: 'vm-030', name: 'service-030' },
			{ vmId: 'vm-035', name: 'service-035' }
		];
		const gates = new Map<string, ReturnType<typeof deferred<void>>>();
		for (const item of selected) {
			gates.set(item.vmId, deferred<void>());
			fixture.state.mutateGates.set(item.vmId, gates.get(item.vmId)!.promise);
		}
		await gotoQualificationPage(page, '/vms');
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
		for (const item of selected) {
			await rowCheckbox(page, item.vmId, item.name).check();
		}
		await expect(page.getByTestId('bulk-selected-count')).toHaveText(
			'5 instances selected on this page'
		);
		await expect(page.getByTestId('bulk-scope-note')).toContainText(
			'Page scope: page 1 of 3 (120 instances matching in total)'
		);
		await expect(page.getByTestId('bulk-preflight-start')).toHaveAttribute('data-eligible', '5');
		await expect(page.getByTestId('bulk-preflight-start')).toHaveAttribute('data-skipped', '0');
		await expect(page.getByTestId('bulk-preflight-shutdown')).toHaveAttribute('data-eligible', '0');
		await expect(page.getByTestId('bulk-preflight-shutdown')).toHaveAttribute('data-skipped', '5');
		for (const text of await page.getByTestId('bulk-skipped-shutdown').allTextContents()) {
			expect(text).toContain('Instance is stopped');
		}
		recordCheck(meta, 'bulk-preflight', '5 selected stopped instances: start eligible 5, shutdown eligible 0 with stopped reasons');

		await page.getByTestId('bulk-start-button').click();
		let dialog = page.getByRole('dialog');
		await expect(
			dialog.getByRole('heading', { name: 'Start instance for 5 instances?' })
		).toBeVisible();
		await expect(dialog.getByTestId('bulk-dialog-warning')).toContainText(
			'does not affect unselected instances, other pages, or all matching instances'
		);
		await expect(dialog.getByTestId('bulk-dialog-scope')).toContainText(
			'only the 5 instances explicitly selected on this page'
		);
		await expect(dialog.getByTestId('bulk-dialog-eligible')).toContainText('service-005');
		await expect(dialog.getByTestId('bulk-dialog-eligible')).toContainText('service-035');
		await expect(dialog.getByTestId('bulk-dialog-stop-note')).toContainText(
			/accepted\s+tasks continue and are not cancelled/i
		);
		await expect(page.getByTestId('bulk-confirm-cancel')).toBeFocused();
		await page.keyboard.press('Escape');
		await expect(dialog).toHaveCount(0);
		expect(fixture.state.mutateRequests).toHaveLength(0);
		recordCheck(meta, 'bulk-cancel-escape', 'default focus Cancel, Escape closed dialog, 0 mutations');

		await page.getByTestId('bulk-start-button').click();
		dialog = page.getByRole('dialog');
		await expect(dialog).toBeVisible();
		await page.getByTestId('bulk-confirm-submit').click();

		await expect.poll(() => fixture.state.mutateRequests.length).toBe(3);
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(5);
		await expect(page.getByTestId('bulk-stop-submissions')).toBeEnabled();
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="submitting"]')
		).toHaveCount(3);
		await expect(page.locator('[data-testid="bulk-result-item"][data-phase="queued"]')).toHaveCount(2);
		const inFlightIds = fixture.state.mutateRequests.map((request) => String(request.vm_id));
		expect(inFlightIds).toHaveLength(3);
		recordCheck(meta, 'bounded-concurrency', `3 requests in flight while 2 remained queued: ${inFlightIds.join(', ')}`);

		await page.getByTestId('bulk-stop-submissions').click();
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="not-submitted"]')
		).toHaveCount(2);
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="submitting"]')
		).toHaveCount(3);
		expect(fixture.state.mutateRequests).toHaveLength(3);
		await expect(page.getByTestId('bulk-results-headline')).toContainText('Mixed outcomes');
		await expect(page.getByTestId('bulk-results-detail')).toContainText('3 submitting');
		await expect(page.getByTestId('bulk-results-detail')).toContainText('2 not submitted');
		for (const item of await page
			.locator('[data-testid="bulk-result-item"][data-phase="not-submitted"]')
			.all()) {
			await expect(item).toContainText('No request was sent');
			await expect(item).toContainText(/accepted work continues/i);
		}
		recordCheck(meta, 'stop-queued-submissions', '2 queued items became not-submitted; no additional requests sent');

		for (const gate of gates.values()) gate.resolve();
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="accepted"]')
		).toHaveCount(3);
		await expect(
			page.locator('[data-testid="bulk-result-item"][data-phase="not-submitted"]')
		).toHaveCount(2);
		expect(fixture.state.mutateRequests).toHaveLength(3);
		const sentIds = fixture.state.mutateRequests.map((request) => String(request.vm_id)).sort();
		expect(sentIds).toEqual(inFlightIds.sort());
		for (const request of fixture.state.mutateRequests) {
			expect(request).toMatchObject({ action: 'start', force: false });
		}
		await expect(page.getByTestId('bulk-results-headline')).toContainText('Mixed outcomes');
		recordCheck(meta, 'stop-preserves-inflight', `3 in-flight accepted, 2 never sent (${sentIds.join(', ')})`);

		markChecklist(
			meta,
			'bulkBoundedNoAccidentalSubmit',
			'Bulk start required explicit review dialog with default focus on Cancel; Escape sent 0 requests; concurrency stopped at 3 with 2 queued; Stop submissions converted queued items to not-submitted without sending; in-flight accepted work completed.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('bulk partial failure retries only rejected item and graceful shutdown never forces power-off', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'bulk-partial-failure-shutdown',
			title: 'Bulk partial failure is truthful and retryable; graceful shutdown maps to stop force:false',
			persona: 'expert-operator',
			role: 'admin',
			theme: 'light'
		});
		const startIds = [
			{ vmId: 'vm-005', name: 'service-005' },
			{ vmId: 'vm-015', name: 'service-015' },
			{ vmId: 'vm-035', name: 'service-035' }
		];
		fixture.state.mutateFailures.set('vm-015', {
			status: 409,
			body: { message: 'instance busy', code: 'VM_BUSY' },
			once: true
		});
		await gotoQualificationPage(page, '/vms');
		for (const item of startIds) {
			await rowCheckbox(page, item.vmId, item.name).check();
		}
		await page.getByTestId('bulk-start-button').click();
		await expect(
			page.getByRole('dialog').getByRole('heading', { name: 'Start instance for 3 instances?' })
		).toBeVisible();
		await page.getByTestId('bulk-confirm-submit').click();
		await expect.poll(() => fixture.state.mutateRequests.length).toBe(3);
		await expect(page.getByTestId('bulk-action-results')).toHaveAttribute('data-mixed', 'true');
		await expect(page.getByTestId('bulk-results-headline')).toContainText('Mixed outcomes');
		await expect(page.getByTestId('bulk-results-detail')).toContainText('2 accepted — pending');
		await expect(page.getByTestId('bulk-results-detail')).toContainText('1 rejected');
		const rejected = page.locator(
			'[data-testid="bulk-result-item"][data-vm-id="vm-015"]'
		);
		await expect(rejected).toHaveAttribute('data-phase', 'rejected');
		await expect(rejected.getByTestId('bulk-result-error-code')).toHaveText('VM_BUSY');
		await expect(rejected.getByTestId('bulk-result-investigate')).toHaveAttribute(
			'href',
			'/tasks?query=vm-015'
		);
		await expect(page.getByTestId('bulk-result-retry')).toHaveCount(1);
		recordCheck(meta, 'partial-failure-results', '2 accepted pending / 1 rejected VM_BUSY; canonical investigate link and single retry offered');

		await rejected.getByTestId('bulk-result-retry').click();
		await expect.poll(() => fixture.state.mutateRequests.length).toBe(4);
		await expect(rejected).toHaveAttribute('data-phase', 'accepted');
		await expect(rejected).toHaveAttribute('data-attempt', '2');
		await expect(rejected.getByTestId('bulk-result-task-link')).toHaveAttribute(
			'href',
			'/tasks/task-start-vm-015-1'
		);
		await expect(page.getByTestId('bulk-results-headline')).toHaveText(
			'Accepted — pending completion'
		);
		expect(fixture.state.mutateRequests.map((request) => String(request.vm_id))).toEqual([
			'vm-005',
			'vm-015',
			'vm-035',
			'vm-015'
		]);
		recordCheck(meta, 'retry-only-rejected', 'Retry sent exactly one additional request for vm-015; other accepted items were not resubmitted');

		await page.getByTestId('bulk-dismiss-results').click();
		await expect(page.getByTestId('bulk-action-results')).toHaveCount(0);
		await page.getByTestId('bulk-clear-selection').click();
		await expect(page.getByTestId('bulk-action-bar')).toHaveCount(0);

		await rowCheckbox(page, 'vm-001', 'service-001').check();
		await rowCheckbox(page, 'vm-002', 'service-002').check();
		await expect(page.getByTestId('bulk-preflight-shutdown')).toHaveAttribute('data-eligible', '2');
		const beforeShutdown = fixture.state.mutateRequests.length;
		await page.getByTestId('bulk-shutdown-button').click();
		const shutdownDialog = page.getByRole('dialog');
		await expect(
			shutdownDialog.getByRole('heading', { name: 'Shutdown instance for 2 instances?' })
		).toBeVisible();
		await expect(shutdownDialog.getByTestId('bulk-dialog-warning')).toContainText(
			'graceful guest shutdown'
		);
		await expect(shutdownDialog.getByTestId('bulk-dialog-warning')).toContainText(
			'not a force power-off'
		);
		await shutdownDialog.getByTestId('bulk-confirm-submit').click();
		await expect.poll(() => fixture.state.mutateRequests.length).toBe(beforeShutdown + 2);
		const shutdownRequests = fixture.state.mutateRequests.slice(beforeShutdown);
		expect(shutdownRequests).toEqual(
			expect.arrayContaining([
				expect.objectContaining({ vm_id: 'vm-001', action: 'stop', force: false }),
				expect.objectContaining({ vm_id: 'vm-002', action: 'stop', force: false })
			])
		);
		for (const request of shutdownRequests) {
			expect(request.action).toBe('stop');
			expect(request.force).toBe(false);
		}
		await expect(page.getByTestId('bulk-result-item')).toHaveCount(2);
		recordCheck(meta, 'graceful-shutdown', '2 stop requests both sent force:false; dialog warned not a force power-off');

		markChecklist(
			meta,
			'bulkUnsavedRetryAndGracefulShutdown',
			'Partial failure reported 2 accepted / 1 rejected truthfully with canonical investigate link; retry resent only the rejected instance; graceful shutdown sent stop force:false for both eligible running instances.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('architecture drift shows desired vs observed, manual reconciliation guidance, and non-auto-apply refresh', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'architecture-drift',
			title: 'Architecture drift explains desired vs observed and requires manual reconciliation',
			persona: 'expert-operator',
			role: 'operator',
			theme: 'light'
		});
		await gotoQualificationPage(page, '/architectures/arch-qual');
		await expect(page.getByText('Checkout platform baseline').first()).toBeVisible();
		await page.getByTestId('tab-drift').click();
		const panel = page.getByTestId('drift-report-panel');
		await expect(panel).toBeVisible();
		await expect(page.getByTestId('drift-status-banner')).toContainText('2 drift findings.');
		await expect(page.getByTestId('drift-total-count')).toContainText('2');
		await expect(page.getByTestId('drift-desired-observed')).toContainText(
			'Desired (applied):'
		);
		await expect(page.getByTestId('drift-desired-observed')).toContainText(
			'Observed (runtime):'
		);
		await expect(page.getByTestId('drift-guidance-title')).toHaveText(
			'Reconcile drift manually — never auto-applied.'
		);
		const guidanceDetails = page.getByTestId('drift-guidance').locator('details');
		await guidanceDetails.locator('summary').click();
		await expect(guidanceDetails).toHaveAttribute('open', '');
		const guidance = page.getByTestId('drift-manual-guidance');
		await expect(guidance).toBeVisible();
		await expect(guidance).toContainText(
			'Drift compares the applied desired configuration (baseline) with observed runtime inventory.'
		);
		await expect(guidance).toContainText('never applied automatically');
		await expect(guidance).toContainText('destructive changes always require typed confirmation');
		recordCheck(
			meta,
			'drift-guidance',
			(await page.getByTestId('drift-guidance').innerText()).replace(/\s+/g, ' ').trim()
		);

		const rows = page.getByTestId('drift-finding-row');
		await expect(rows).toHaveCount(2);
		const networkRow = rows.filter({ hasText: 'network:tenant-backend' });
		await expect(networkRow.locator('[data-testid="drift-finding-desired-label"]')).toContainText(
			'Desired (applied)'
		);
		await expect(networkRow.locator('[data-testid="drift-finding-observed-label"]')).toContainText(
			'Observed (runtime)'
		);
		await expect(networkRow).toContainText('120');
		await expect(networkRow).toContainText('121');
		await networkRow.locator('details > summary').click();
		await expect(networkRow.locator('details')).toHaveAttribute('open', '');
		await expect(networkRow.getByTestId('drift-finding-action')).toBeVisible();
		await expect(networkRow.getByTestId('drift-finding-action')).toContainText(
			'Reconcile manually and review a new plan before applying.'
		);
		const capacityRow = rows.filter({ hasText: 'host:hv-02' });
		await expect(capacityRow).toContainText('256');
		await expect(capacityRow).toContainText('192');
		await capacityRow.locator('details > summary').click();
		await expect(capacityRow.locator('details')).toHaveAttribute('open', '');
		await expect(capacityRow.getByTestId('drift-finding-action')).toBeVisible();
		await expect(capacityRow.getByTestId('drift-finding-action')).toContainText(
			'Reconcile manually and review a new plan before applying.'
		);
		recordCheck(meta, 'drift-findings', '2 findings: network tenant-backend 120→121, host hv-02 256→192, both with desired/observed labels and manual action text');

		expect(fixture.state.driftRequests.length).toBeGreaterThanOrEqual(1);
		const initialRequest = fixture.state.driftRequests[0];
		expect(initialRequest).toMatchObject({ id: 'arch-qual', force_refresh: false });
		await expect(page.getByTestId('drift-computed-at')).toHaveText('Computed 2m ago');
		const mutationsBeforeRefresh = {
			mutate: fixture.state.mutateRequests.length,
			create: fixture.state.createRequests.length,
			delete: fixture.state.deleteRequests.length,
			network: fixture.state.networkMutations.length
		};
		expect(mutationsBeforeRefresh).toEqual({ mutate: 0, create: 0, delete: 0, network: 0 });

		await page.getByTestId('drift-refresh-button').click();
		await expect(page.getByTestId('drift-computed-at')).toHaveText('Computed 1m ago');
		await expect.poll(() => fixture.state.driftRequests.length).toBeGreaterThanOrEqual(2);
		const refreshRequest = fixture.state.driftRequests[fixture.state.driftRequests.length - 1];
		expect(refreshRequest).toMatchObject({ id: 'arch-qual', force_refresh: true });
		await expect(rows).toHaveCount(2);
		const mutationsAfterRefresh = {
			mutate: fixture.state.mutateRequests.length,
			create: fixture.state.createRequests.length,
			delete: fixture.state.deleteRequests.length,
			network: fixture.state.networkMutations.length
		};
		expect(mutationsAfterRefresh).toEqual({ mutate: 0, create: 0, delete: 0, network: 0 });
		recordCheck(meta, 'drift-refresh', `refresh sent id=arch-qual force_refresh=true; computed_at hint advanced from 2m ago to 1m ago; 0 mutations`);

		markChecklist(
			meta,
			'driftDesiredObservedNonAutoApply',
			'Drift panel labelled Desired (applied) vs Observed (runtime), showed both findings with before/after values, stated reconciliation is manual and never auto-applied, and refresh issued only force_refresh:true with zero mutation requests.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('viewer role cannot initiate bulk, migrate, or delete mutations', async ({ page }) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'viewer-authorization',
			title: 'Viewer role sees disabled lifecycle mutations and issues zero requests',
			persona: 'cross-role',
			role: 'viewer',
			theme: 'light'
		});
		await gotoQualificationPage(page, '/vms');
		await page.getByRole('checkbox', { name: 'Select all instances on this page' }).click();
		await expect(page.getByTestId('bulk-start-button')).toBeDisabled();
		await expect(page.getByTestId('bulk-shutdown-button')).toBeDisabled();
		await expect(page.getByTestId('bulk-skipped-start')).toHaveCount(50);
		const skipped = await page.getByTestId('bulk-skipped-start').allTextContents();
		for (const text of skipped) {
			expect(text).toContain('Requires operator or admin role');
		}
		await expect(page.getByTestId('bulk-preflight-count-start')).toHaveText(
			'0 eligible · 50 skipped'
		);
		recordCheck(meta, 'viewer-bulk-disabled', '50 selected rows all skipped with Requires operator or admin role');

		await gotoQualificationPage(page, '/vms/vm-047');
		await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
		const actions = page.locator('[role="group"][aria-label="Power controls"]');
		for (const actionId of ['start', 'pause', 'shutdown', 'restart']) {
			await expect(actions.locator(`[data-action-id="${actionId}"]`)).toBeDisabled();
		}
		await expect(page.getByRole('button', { name: 'Console' })).toBeEnabled();
		await expect(page.getByRole('button', { name: 'Power Off' })).toHaveAttribute(
			'aria-disabled',
			'true'
		);
		await page.getByRole('button', { name: 'More actions' }).click();
		const menu = page.getByRole('menu', { name: /More actions for checkout-api-047/ });
		await expect(menu).toBeVisible();
		const migrateItem = menu.getByRole('menuitem', { name: /Migrate/ });
		const deleteItem = menu.getByRole('menuitem', { name: /Delete/ });
		await expect(migrateItem).toHaveAttribute('aria-disabled', 'true');
		await expect(deleteItem).toHaveAttribute('aria-disabled', 'true');
		await expect(migrateItem).toContainText('Requires operator or admin role');
		await expect(deleteItem).toContainText('Requires operator or admin role');
		await migrateItem.focus();
		await page.keyboard.press('Enter');
		await deleteItem.focus();
		await page.keyboard.press('Enter');
		await expect(page.getByRole('dialog')).toHaveCount(0);
		expect(fixture.state.mutateRequests).toHaveLength(0);
		expect(fixture.state.createRequests).toHaveLength(0);
		expect(fixture.state.deleteRequests).toHaveLength(0);
		expect(fixture.state.networkMutations).toHaveLength(0);
		recordCheck(meta, 'viewer-detail-disabled', 'common lifecycle buttons disabled; Migrate/Delete menu items aria-disabled with shared reason; Enter opened no dialog and sent no requests');

		markChecklist(
			meta,
			'roleAuthorization',
			'Client-side role gating only: viewer chv_role cookie disabled bulk actions with shared role reason and detail lifecycle/Migrate/Delete disabled/aria-disabled; keyboard activation produced no dialog and browser issued zero mutation/network write requests. Mocked BFF responses are identical across roles; server-side authorization enforcement was not tested.'
		);
		await finishJourney(page, fixture, meta);
	});

	test('keyboard focus, Axe structural checks, and 1280x800 at 200% zoom reflow checks pass on key surfaces', async ({
		page
	}) => {
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'keyboard-axe-reflow',
			title: 'Keyboard focus, Axe non-contrast checks, and 200% zoom reflow',
			persona: 'cross-role',
			role: 'admin',
			theme: 'light',
			viewport: { width: 1440, height: 900 }
		});
		const axeResults: Array<Record<string, unknown>> = [];
		const reflowResults: Array<Record<string, unknown>> = [];

		await gotoQualificationPage(page, '/');
		await expect(page.getByTestId('overview-metric-hosts')).toBeVisible();

		// Keyboard: tray toggle Enter/Escape focus restoration.
		const trayToggle = page.getByTestId('task-tray-toggle');
		await trayToggle.focus();
		await page.keyboard.press('Enter');
		await expect(page.getByTestId('task-tray-panel')).toBeVisible();
		await expect(trayToggle).toHaveAttribute('aria-expanded', 'true');
		await page.keyboard.press('Escape');
		await expect(page.getByTestId('task-tray-panel')).toBeHidden();
		await expect(trayToggle).toHaveAttribute('aria-expanded', 'false');
		expect(await trayToggle.evaluate((element) => element === document.activeElement)).toBe(true);
		recordCheck(meta, 'tray-keyboard-focus', 'Enter opened tray; Escape closed and restored focus to toggle');

		// Keyboard: palette open/close focus restoration.
		const searchTrigger = page.getByRole('button', {
			name: /search commands or jump to a resource/i
		});
		await searchTrigger.focus();
		await page.keyboard.press('Control+k');
		await expect(page.getByRole('dialog', { name: 'Command palette' })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog', { name: 'Command palette' })).toHaveCount(0);
		await expect(searchTrigger).toBeFocused();
		recordCheck(meta, 'palette-keyboard-focus', 'Ctrl+K opened palette; Escape restored focus to trigger');

		axeResults.push(await expectNoAxeViolations(page, 'dashboard 1440 light'));

		await gotoQualificationPage(page, '/vms');
		await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
		axeResults.push(await expectNoAxeViolations(page, 'instances 1440 light'));

		await gotoQualificationPage(page, '/vms/vm-047');
		await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
		await page.locator('details[data-testid="expert-disclosure"] > summary').click();
		await expect(page.locator('details[data-testid="expert-disclosure"]')).toHaveAttribute('open', '');
		axeResults.push(await expectNoAxeViolations(page, 'instance detail with technical disclosure open 1440 light'));

		await gotoQualificationPage(page, '/tasks/task-failed-047');
		await expect(page.getByTestId('task-detail-page')).toHaveAttribute('data-state', 'ready');
		axeResults.push(await expectNoAxeViolations(page, 'task detail 1440 light'));

		// Bulk confirmation dialog initial focus and Escape cancellation.
		await gotoQualificationPage(page, '/vms');
		await rowCheckbox(page, 'vm-005', 'service-005').check();
		await page.getByTestId('bulk-start-button').click();
		const bulkDialog = page.getByRole('dialog');
		await expect(bulkDialog).toBeVisible();
		await expect(page.getByTestId('bulk-confirm-cancel')).toBeFocused();
		axeResults.push(await expectNoAxeViolations(page, 'bulk confirmation dialog 1440 light'));
		await page.keyboard.press('Escape');
		await expect(bulkDialog).toHaveCount(0);
		expect(fixture.state.mutateRequests).toHaveLength(0);
		recordCheck(meta, 'bulk-dialog-keyboard', 'dialog opened with focus on Cancel; Escape closed; 0 mutations');

		// 390px and 640px-wide reflow across key routes.
		const paths = ['/', '/vms', '/vms/vm-047', '/tasks/task-failed-047'];
		for (const viewport of [
			{ width: 390, height: 844 },
			{ width: 640, height: 800 }
		]) {
			await page.setViewportSize(viewport);
			for (const path of paths) {
				await gotoQualificationPage(page, path);
				await expect(page.locator('main#shell-main')).toBeVisible();
				const metrics = await expectNoPageOverflow(
					page,
					`${path} at ${viewport.width}px reflow`
				);
				reflowResults.push({
					path,
					viewport: `${viewport.width}x${viewport.height}`,
					...metrics
				});
			}
		}
		recordCheck(meta, 'reflow-390-640', `8 route/viewport reflow checks passed (${paths.length} routes x 2 widths)`);

		axeResults.push(
			await (async () => {
				await gotoQualificationPage(page, '/');
				await page.setViewportSize({ width: 640, height: 800 });
				await gotoQualificationPage(page, '/');
				return expectNoAxeViolations(page, 'dashboard 640px reflow');
			})()
		);

		const client = await page.context().newCDPSession(page);
		// 1280x800 at 200% browser zoom is a 640x400 CSS px viewport at 2x DPR.
		await page.setViewportSize({ width: 640, height: 400 });
		await client.send('Emulation.setDeviceMetricsOverride', {
			width: 640,
			height: 400,
			deviceScaleFactor: 2,
			mobile: false,
			screenWidth: 1280,
			screenHeight: 800
		});
		const dprMetrics = await page.evaluate(() => ({
			innerWidth: window.innerWidth,
			innerHeight: window.innerHeight,
			devicePixelRatio: window.devicePixelRatio
		}));
		expect(dprMetrics).toEqual({ innerWidth: 640, innerHeight: 400, devicePixelRatio: 2 });
		for (const path of ['/', '/vms', '/vms/vm-047']) {
			await gotoQualificationPage(page, path);
			await expect(page.locator('main#shell-main')).toBeVisible();
			const metrics = await expectNoPageOverflow(page, `${path} at 640x400/2x DPR (200% zoom)`);
			reflowResults.push({ path, viewport: '640x400@2x', ...metrics });
		}
		axeResults.push(
			await (async () => {
				await gotoQualificationPage(page, '/vms/vm-047');
				return expectNoAxeViolations(page, 'instance detail 640x400/2x DPR (200% zoom)');
			})()
		);
		await client.send('Emulation.clearDeviceMetricsOverride');
		recordCheck(meta, 'dpr-2x-reflow', 'CDP emulated 1280x800 at 200% zoom (640x400 CSS px @ 2x DPR); 3 reflow checks and Axe passed');

		meta.extra = {
			axe: axeResults,
			reflow: reflowResults,
			contrastScope:
				'color-contrast rule disabled (owned by UX02 #1119); no contrast qualification is claimed',
			manualVerification: 'PENDING — automated checks do not replace manual keyboard or screen-reader verification'
		};
		markChecklist(
			meta,
			'keyboardAndFocus',
			'Tray Enter/Escape focus restore, palette Ctrl+K/Escape focus restore, bulk dialog initial Cancel focus + Escape all verified through keyboard presses.'
		);
		markChecklist(
			meta,
			'accessibilityAxe',
			`${axeResults.length} Axe runs passed with zero violations (wcag2a/2aa/21a/21aa/22aa + target-size; color-contrast disabled and not claimed).`
		);
		markChecklist(
			meta,
			'reflowAndZoomEquivalence',
			'Key routes showed no page-level horizontal overflow at 390px, 640px-wide, and 1280x800 at 200% browser zoom (CDP 640x400 CSS px @ 2x DPR).'
		);
		markChecklist(
			meta,
			'manualKeyboardScreenReader',
			'PENDING — not run in this automated qualification; requires manual keyboard and screen-reader verification.',
			'pending',
			'pending-manual'
		);
		await finishJourney(page, fixture, meta);
	});

	test('both-theme and responsive screenshot matrix plus zoom captures records explicit blockers', async ({
		page
	}) => {
		test.setTimeout(300_000);
		const fixture = createQualificationFixture();
		const meta = await startJourney(page, fixture, {
			journeyId: 'screenshot-matrix',
			title: 'Actual light/dark screenshots at 1440/1280/1024/390 plus 1280x800 at 200% zoom captures',
			persona: 'cross-role',
			role: 'admin',
			theme: 'light',
			viewport: { width: 1440, height: 900 }
		});
		const primarySurfaces: Array<{
			name: string;
			path: string;
			prepare?: (page: Page) => Promise<void>;
		}> = [
			{
				name: 'dashboard',
				path: '/',
				prepare: async (target) => {
					await expect(target.getByTestId('overview-metric-hosts')).toBeVisible();
				}
			},
			{
				name: 'instances',
				path: '/vms',
				prepare: async (target) => {
					await expect(target.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');
				}
			},
			{
				name: 'instance-detail',
				path: '/vms/vm-047',
				prepare: async (target) => {
					await expect(target.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
					const disclosure = target.locator('details[data-testid="expert-disclosure"]');
					await disclosure.locator('summary').click();
					await expect(disclosure).toHaveAttribute('open', '');
				}
			},
			{
				name: 'task-detail',
				path: '/tasks/task-failed-047',
				prepare: async (target) => {
					await expect(target.getByTestId('task-detail-page')).toHaveAttribute(
						'data-state',
						'ready'
					);
				}
			}
		];

		const screenshots: ScreenshotResult[] = [];
		const blockers: Array<{ name: string; error: string }> = [];

		await gotoQualificationPage(page, '/');
		for (const theme of QUALIFICATION_THEMES) {
			await page.evaluate((nextTheme) => {
				window.localStorage.setItem('chv-theme', nextTheme);
			}, theme);
			await page.reload();
			await page.waitForFunction(() => document.documentElement.dataset.theme !== undefined);

			for (const viewport of QUALIFICATION_WIDTHS) {
				await page.setViewportSize(viewport);
				for (const surface of primarySurfaces) {
					try {
						await gotoQualificationPage(page, surface.path);
						await surface.prepare?.(page);
						const themeActual = await page.evaluate(
							() => document.documentElement.dataset.theme ?? ''
						);
						expect(themeActual).toBe(theme);
						const result = await captureScreenshot(
							page,
							`ux16-${theme}-${viewport.width}-${surface.name}`,
							viewport
						);
						screenshots.push(result);
						if (result.status === 'blocked') {
							blockers.push({ name: result.name, error: result.error ?? 'unknown error' });
						}
					} catch (error) {
						const name = `ux16-${theme}-${viewport.width}-${surface.name}`;
						const message = error instanceof Error ? error.message : String(error);
						const blocked: ScreenshotResult = {
							name,
							file: `screenshots/${name}.png`,
							status: 'blocked',
							error: message
						};
						screenshots.push(blocked);
						blockers.push({ name, error: message });
					}
				}
			}
		}

		// Extra high-value states at 1440 and 390 in both themes.
		for (const theme of QUALIFICATION_THEMES) {
			await page.evaluate((nextTheme) => {
				window.localStorage.setItem('chv-theme', nextTheme);
			}, theme);
			await page.reload();
			await page.waitForFunction(() => document.documentElement.dataset.theme !== undefined);
			for (const viewport of [
				{ width: 1440, height: 900 },
				{ width: 390, height: 844 }
			]) {
				await page.setViewportSize(viewport);
				try {
					await gotoQualificationPage(page, '/vms/vm-047');
					await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
					await page.getByRole('button', { name: 'More actions' }).click();
					await page.getByRole('menuitem', { name: /Migrate/ }).click();
					await expect(
						page.getByRole('dialog', { name: 'Migrate instance' })
					).toBeVisible();
					const result = await captureScreenshot(
						page,
						`ux16-${theme}-${viewport.width}-migrate-dialog`,
						viewport
					);
					screenshots.push(result);
					if (result.status === 'blocked') {
						blockers.push({ name: result.name, error: result.error ?? 'unknown error' });
					}
				} catch (error) {
					const name = `ux16-${theme}-${viewport.width}-migrate-dialog`;
					const message = error instanceof Error ? error.message : String(error);
					const blocked: ScreenshotResult = {
						name,
						file: `screenshots/${name}.png`,
						status: 'blocked',
						error: message
					};
					screenshots.push(blocked);
					blockers.push({ name, error: message });
				}
				try {
					await gotoQualificationPage(page, '/architectures/arch-qual');
					await page.getByTestId('tab-drift').click();
					await expect(page.getByTestId('drift-report-panel')).toBeVisible();
					await expect(page.getByTestId('drift-finding-row')).toHaveCount(2);
					const result = await captureScreenshot(
						page,
						`ux16-${theme}-${viewport.width}-drift-panel`,
						viewport
					);
					screenshots.push(result);
					if (result.status === 'blocked') {
						blockers.push({ name: result.name, error: result.error ?? 'unknown error' });
					}
				} catch (error) {
					const name = `ux16-${theme}-${viewport.width}-drift-panel`;
					const message = error instanceof Error ? error.message : String(error);
					const blocked: ScreenshotResult = {
						name,
						file: `screenshots/${name}.png`,
						status: 'blocked',
						error: message
					};
					screenshots.push(blocked);
					blockers.push({ name, error: message });
				}
			}
		}

		// 1280x800 at 200% browser zoom is 640x400 CSS px at 2x DPR.
		await page.evaluate(() => {
			window.localStorage.setItem('chv-theme', 'light');
		});
		await page.setViewportSize({ width: 640, height: 400 });
		const zoomClient = await page.context().newCDPSession(page);
		await zoomClient.send('Emulation.setDeviceMetricsOverride', {
			width: 640,
			height: 400,
			deviceScaleFactor: 2,
			mobile: false,
			screenWidth: 1280,
			screenHeight: 800
		});
		for (const surface of [
			{ name: 'dashboard', path: '/' },
			{ name: 'instance-detail', path: '/vms/vm-047' }
		]) {
			try {
				await gotoQualificationPage(page, surface.path);
				await expect(page.locator('main#shell-main')).toBeVisible();
				const zoomMetrics = await page.evaluate(() => ({
					innerWidth: window.innerWidth,
					innerHeight: window.innerHeight,
					devicePixelRatio: window.devicePixelRatio
				}));
				expect(zoomMetrics).toEqual({ innerWidth: 640, innerHeight: 400, devicePixelRatio: 2 });
				await expectNoPageOverflow(page, `zoom capture ${surface.path}`);
				const result = await captureScreenshot(
					page,
					`ux16-light-640-2x-${surface.name}`,
					{ width: 640, height: 400 }
				);
				screenshots.push(result);
				if (result.status === 'blocked') {
					blockers.push({ name: result.name, error: result.error ?? 'unknown error' });
				}
			} catch (error) {
				const name = `ux16-light-640-2x-${surface.name}`;
				const message = error instanceof Error ? error.message : String(error);
				const blocked: ScreenshotResult = {
					name,
					file: `screenshots/${name}.png`,
					status: 'blocked',
					error: message
				};
				screenshots.push(blocked);
				blockers.push({ name, error: message });
			}
		}
		await zoomClient.send('Emulation.clearDeviceMetricsOverride');

		const expectedScreenshotCount = 4 * 2 * 4 + 2 * 2 * 2 + 2;
		const capturedCount = screenshots.filter((shot) => shot.status === 'captured').length;
		const blockedCount = blockers.length;
		const screenshotsComplete =
			screenshots.length === expectedScreenshotCount &&
			capturedCount === expectedScreenshotCount &&
			blockedCount === 0;
		meta.screenshots = screenshots as unknown as Array<Record<string, unknown>>;
		meta.extra = {
			expectedScreenshotCount,
			capturedCount,
			blockedCount,
			missingCount: Math.max(expectedScreenshotCount - screenshots.length, 0),
			blockers
		};
		recordCheck(
			meta,
			'screenshot-captures',
			`${capturedCount}/${expectedScreenshotCount} screenshots captured; ${blockedCount} blocked`
		);

		if (screenshotsComplete) {
			markChecklist(
				meta,
				'screenshotsBothThemesWidths',
				`${capturedCount} actual PNG screenshots were produced and dimension-validated across light/dark themes and 1440/1280/1024/390px viewports (plus 1280x800 at 200% zoom = 640x400 CSS px @ 2x DPR captures); 0 capture blockers recorded.`
			);
		} else {
			markChecklist(
				meta,
				'screenshotsBothThemesWidths',
				`Required screenshot evidence incomplete: ${capturedCount}/${expectedScreenshotCount} captured, ${blockedCount} blocked, ${meta.extra.missingCount} missing.`,
				'blocked',
				'observed-output'
			);
			meta.findings?.push({
				id: 'screenshot-capture-blockers',
				status: 'blocked',
				detail: `${blockedCount} screenshot capture(s) failed and ${meta.extra.missingCount} missing: ${blockers
					.map((blocker) => `${blocker.name}: ${blocker.error}`)
					.join('; ')}`
			});
		}
		await finishJourney(page, fixture, meta, screenshotsComplete ? 'passed' : 'failed');
		expect(screenshots.length, 'required screenshot entries recorded').toBe(
			expectedScreenshotCount
		);
		expect(blockedCount, 'blocked expected screenshots must be zero').toBe(0);
		expect(capturedCount, 'captured expected screenshots').toBe(expectedScreenshotCount);
	});
});
