import { test, expect, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import {
	createQualificationFixture,
	gotoQualificationPage,
	type QualificationTheme
} from './ux16-qualification-fixtures';
import { waitForHydration } from './helpers';

/**
 * Epic #1175 / #1176 compact-density measurement.
 *
 * Measures real rendered geometry, typography and control dimensions against
 * the deterministic 120-instance qualification fixture at 1440x900 and
 * 1280x800. When UX16_DENSITY_OUT is set, writes a machine-readable JSON file
 * to that directory. Measurements are browser geometry only; they do not
 * substitute for manual accessibility or operator usability sessions.
 */

const VIEWPORTS = [
	{ width: 1440, height: 900 },
	{ width: 1280, height: 800 }
] as const;
const THEMES: QualificationTheme[] = ['light', 'dark'];

type Rect = { x: number; y: number; width: number; height: number };
type FontFaceEvidence = {
	family: string;
	weight: string;
	style: string;
	status: FontFaceLoadStatus;
};
type FontEvidence = {
	loads: { sans: number; mono400: number; mono500: number; mono600: number };
	faces: {
		sans: { total: number; loaded: number; loadedWeights: string[] };
		mono: { total: number; loaded: number; loadedWeights: string[] };
	};
	rendered: {
		sample: string;
		sans: {
			withMonospaceFallback: number;
			withSerifFallback: number;
			fallbackDelta: number;
			fallbackPairDelta: number;
			usesBundledFamily: boolean;
		};
		mono: {
			withMonospaceFallback: number;
			withSansFallback: number;
			fallbackDelta: number;
			fallbackPairDelta: number;
			usesBundledFamily: boolean;
		};
	};
	bodyFontStack: string;
};

function round2(value: number): number {
	return Math.round(value * 100) / 100;
}

async function waitForFonts(page: Page) {
	await page.evaluate(async () => {
		await document.fonts.load('400 14px "IBM Plex Sans Variable"', 'CHV IBM Plex 0123456789');
		await document.fonts.load('400 12px "IBM Plex Mono"', 'CHV IBM Plex 0123456789');
		await document.fonts.load('500 12px "IBM Plex Mono"', 'CHV IBM Plex 0123456789');
		await document.fonts.load('600 12px "IBM Plex Mono"', 'CHV IBM Plex 0123456789');
		await document.fonts.ready;
	});
}

async function measureFonts(page: Page): Promise<FontEvidence> {
	return page.evaluate(async () => {
		const sample = 'CHV IBM Plex 0123456789 mmmwww';
		const sansLoaded = await document.fonts.load(
			'400 14px "IBM Plex Sans Variable"',
			sample
		);
		const mono400Loaded = await document.fonts.load('400 12px "IBM Plex Mono"', sample);
		const mono500Loaded = await document.fonts.load('500 12px "IBM Plex Mono"', sample);
		const mono600Loaded = await document.fonts.load('600 12px "IBM Plex Mono"', sample);
		await document.fonts.ready;

		const faces: FontFaceEvidence[] = Array.from(document.fonts).map((face) => ({
			family: face.family.replace(/^["']|["']$/g, ''),
			weight: face.weight,
			style: face.style,
			status: face.status
		}));
		const weightMatches = (faceWeight: string, requested: string) => {
			const tokens = faceWeight.trim().split(/\s+/).map(Number);
			const wanted = Number(requested);
			if (tokens.length === 0 || tokens.some((token) => Number.isNaN(token))) return false;
			if (tokens.length === 1) return tokens[0] === wanted;
			return wanted >= Math.min(...tokens) && wanted <= Math.max(...tokens);
		};
		const familySummary = (family: string, requestedWeights: string[]) => {
			const matching = faces.filter((face) => face.family === family);
			const loadedFaces = matching.filter((face) => face.status === 'loaded');
			const loadedWeights = requestedWeights.filter((weight) =>
				loadedFaces.some((face) => weightMatches(face.weight, weight))
			);
			return { total: matching.length, loaded: loadedFaces.length, loadedWeights };
		};

		const canvas = document.createElement('canvas');
		const ctx = canvas.getContext('2d');
		const measure = (font: string) => {
			if (!ctx) return 0;
			ctx.font = font;
			return Math.round(ctx.measureText(sample).width * 100) / 100;
		};
		const sansWithMonospaceFallback = measure('48px "IBM Plex Sans Variable", monospace');
		const sansWithSerifFallback = measure('48px "IBM Plex Sans Variable", serif');
		const monoWithMonospaceFallback = measure('48px "IBM Plex Mono", monospace');
		const monoWithSansFallback = measure('48px "IBM Plex Mono", sans-serif');
		const genericMonospace = measure('48px monospace');
		const genericSerif = measure('48px serif');
		const genericSans = measure('48px sans-serif');
		const sansFallbackDelta = Math.round(Math.abs(sansWithMonospaceFallback - sansWithSerifFallback) * 100) / 100;
		const monoFallbackDelta = Math.round(Math.abs(monoWithMonospaceFallback - monoWithSansFallback) * 100) / 100;

		return {
			loads: {
				sans: sansLoaded.length,
				mono400: mono400Loaded.length,
				mono500: mono500Loaded.length,
				mono600: mono600Loaded.length
			},
			faces: {
				sans: familySummary('IBM Plex Sans Variable', ['400']),
				mono: familySummary('IBM Plex Mono', ['400', '500', '600'])
			},
			rendered: {
				sample,
				sans: {
					withMonospaceFallback: sansWithMonospaceFallback,
					withSerifFallback: sansWithSerifFallback,
					fallbackDelta: sansFallbackDelta,
					fallbackPairDelta: Math.round(Math.abs(genericMonospace - genericSerif) * 100) / 100,
					usesBundledFamily: sansFallbackDelta <= 0.1
				},
				mono: {
					withMonospaceFallback: monoWithMonospaceFallback,
					withSansFallback: monoWithSansFallback,
					fallbackDelta: monoFallbackDelta,
					fallbackPairDelta: Math.round(Math.abs(genericMonospace - genericSans) * 100) / 100,
					usesBundledFamily: monoFallbackDelta <= 0.1
				}
			},
			bodyFontStack: getComputedStyle(document.body).fontFamily
		};
	});
}

async function measureInventory(page: Page) {
	await gotoQualificationPage(page, '/vms');
	await expect(page.getByTestId('pager-page-label')).toBeVisible();
	const fonts = await measureFonts(page);
	const geometry = await page.evaluate(() => {
		const rect = (el: Element | null): Rect | null => {
			if (!el) return null;
			const r = el.getBoundingClientRect();
			return {
				x: Math.round(r.x * 100) / 100,
				y: Math.round(r.y * 100) / 100,
				width: Math.round(r.width * 100) / 100,
				height: Math.round(r.height * 100) / 100
			};
		};
		const style = (el: Element | null) => {
			if (!el) return null;
			const s = getComputedStyle(el);
			return {
				fontFamily: s.fontFamily,
				fontSize: parseFloat(s.fontSize),
				lineHeight: s.lineHeight,
				color: s.color,
				backgroundColor: s.backgroundColor
			};
		};
		const main = document.querySelector<HTMLElement>('main#shell-main');
		const pageRoot = document.querySelector('[data-testid="inventory-list-page"]');
		const h1 = pageRoot?.querySelector('h1') ?? document.querySelector('h1');
		const table = (pageRoot ?? document).querySelector('table');
		const tableRegion = table?.parentElement ?? null;
		const thead = table?.querySelector('thead');
		const headers = Array.from(table?.querySelectorAll('thead th') ?? []);
		const textHeader =
			headers.find((header) => !header.querySelector('input[type="checkbox"]')) ?? headers[0] ?? null;
		const rows = Array.from(table?.querySelectorAll('tbody tr') ?? []);
		const rowRects = rows.map((row) => row.getBoundingClientRect());
		const firstRow = rows[0] ?? null;
		const firstCell =
			Array.from(firstRow?.querySelectorAll('td') ?? []).find(
				(cell) => !cell.querySelector('input[type="checkbox"]')
			) ?? null;
		const mainRect = main?.getBoundingClientRect() ?? null;
		const clip = {
			top: Math.max(0, mainRect?.top ?? 0),
			bottom: Math.min(window.innerHeight, mainRect?.bottom ?? window.innerHeight),
			left: Math.max(0, mainRect?.left ?? 0),
			right: Math.min(window.innerWidth, mainRect?.right ?? window.innerWidth)
		};
		const rowIsFullyVisible = (r: DOMRect) =>
			r.top >= clip.top - 0.01 &&
			r.bottom <= clip.bottom + 0.01 &&
			r.left >= clip.left - 0.01 &&
			r.right <= clip.right + 0.01;
		const rowIntersectsClip = (r: DOMRect) =>
			r.bottom > clip.top && r.top < clip.bottom && r.right > clip.left && r.left < clip.right;
		const fullyVisibleRowRects = rowRects.filter(rowIsFullyVisible);
		const visibleRowRects = rowRects.filter(rowIntersectsClip);

		const createButton =
			Array.from(document.querySelectorAll('button')).find((button) =>
				/create instance/i.test(button.textContent ?? '')
			) ?? null;
		const primaryFilter =
			(document.querySelector('.primary-filter .filter-input') ??
				document.querySelector('.filter-input')) as HTMLInputElement | null;
		const filterToggle = document.querySelector('.filter-toggle');
		const sortButton = document.querySelector('thead button');
		const helpButton = document.querySelector('.inventory-metric-help');
		const contextToggle = document.querySelector('.inventory-context summary');
		const controls = {
			createButton: rect(createButton),
			searchFilter: rect(primaryFilter),
			filterToggle: rect(filterToggle),
			sortButton: rect(sortButton),
			metricHelp: rect(helpButton),
			contextToggle: rect(contextToggle)
		};
		const mainStyle = main ? getComputedStyle(main) : null;

		return {
			viewport: {
				width: window.innerWidth,
				height: window.innerHeight,
				devicePixelRatio: window.devicePixelRatio
			},
			theme: document.documentElement.dataset.theme ?? null,
			pageTitle: {
				text: h1?.textContent?.trim() ?? null,
				rect: rect(h1),
				style: style(h1)
			},
			layout: {
				main: rect(main),
				pageRoot: rect(pageRoot),
				tableRegion: rect(tableRegion),
				table: rect(table),
				tableWidthRatioOfMain:
					main && table
						? Math.round(
								(table.getBoundingClientRect().width / main.getBoundingClientRect().width) * 1000
							) / 1000
						: null
			},
			mainClipping: {
				clip,
				overflowY: mainStyle?.overflowY ?? null,
				scrollTop: main?.scrollTop ?? null,
				scrollHeight: main?.scrollHeight ?? null,
				clientHeight: main?.clientHeight ?? null
			},
			table: {
				headerTop: thead ? Math.round(thead.getBoundingClientRect().top * 100) / 100 : null,
				headerHeight: textHeader
					? Math.round(textHeader.getBoundingClientRect().height * 100) / 100
					: null,
				headerClass: textHeader?.className ?? null,
				headerStyle: style(textHeader),
				headerFontSize: textHeader ? parseFloat(getComputedStyle(textHeader).fontSize) : null,
				rowCount: rows.length,
				rowHeight: firstRow ? Math.round(firstRow.getBoundingClientRect().height * 100) / 100 : null,
				cellFontSize: firstCell ? parseFloat(getComputedStyle(firstCell).fontSize) : null,
				cellStyle: style(firstCell),
				fullyVisibleRows: fullyVisibleRowRects.length,
				visibleRows: visibleRowRects.length,
				lastFullyVisibleRowBottom:
					fullyVisibleRowRects.length > 0
						? Math.round(Math.max(...fullyVisibleRowRects.map((r) => r.bottom)) * 100) / 100
						: null,
				lastVisibleRowBottom:
					visibleRowRects.length > 0
						? Math.round(Math.max(...visibleRowRects.map((r) => r.bottom)) * 100) / 100
						: null
			},
			controls
		};
	});
	return { ...geometry, fonts };
}

async function measureInstanceDetail(page: Page) {
	await gotoQualificationPage(page, '/vms/vm-047');
	await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
	await waitForFonts(page);
	return page.evaluate(() => {
		const rect = (el: Element | null): Rect | null => {
			if (!el) return null;
			const r = el.getBoundingClientRect();
			return {
				x: Math.round(r.x * 100) / 100,
				y: Math.round(r.y * 100) / 100,
				width: Math.round(r.width * 100) / 100,
				height: Math.round(r.height * 100) / 100
			};
		};
		const styleFont = (el: Element | null) => {
			if (!el) return null;
			const s = getComputedStyle(el);
			return {
				fontFamily: s.fontFamily,
				fontSize: parseFloat(s.fontSize),
				lineHeight: s.lineHeight
			};
		};
		const within = (child: Element | null, parent: Element | null) => {
			if (!child || !parent) return false;
			const c = child.getBoundingClientRect();
			const p = parent.getBoundingClientRect();
			return (
				c.left >= p.left - 0.5 &&
				c.right <= p.right + 0.5 &&
				c.top >= p.top - 0.5 &&
				c.bottom <= p.bottom + 0.5
			);
		};
		const heading =
			Array.from(document.querySelectorAll('h1,h2')).find(
				(el) => el.textContent?.trim() === 'checkout-api-047'
			) ?? null;
		const main = document.querySelector('main#shell-main');
		const header = heading?.closest('header') ?? null;
		const actionButtons = Array.from(
			document.querySelectorAll('[role="group"][aria-label="Instance actions"] button')
		);
		const disclosure = document.querySelector('details[data-testid="expert-disclosure"]');
		const technical = disclosure?.querySelector('summary') ?? null;
		const resourceHeader = heading?.closest('header, [data-testid], section') ?? null;
		return {
			viewport: {
				width: window.innerWidth,
				height: window.innerHeight,
				devicePixelRatio: window.devicePixelRatio
			},
			theme: document.documentElement.dataset.theme ?? null,
			heading: {
				rect: rect(heading),
				style: styleFont(heading),
				withinMain: within(heading, main)
			},
			headerContainer: rect(header),
			headerWithinMain: within(header, main),
			resourceHeaderContainer: rect(resourceHeader),
			resourceHeaderWithinMain: within(resourceHeader, main),
			main: rect(main),
			actionButtons: actionButtons.map((button) => ({
				label: button.textContent?.trim() ?? null,
				rect: rect(button),
				withinMain: within(button, main)
			})),
			actionButtonHeights: actionButtons.map(
				(button) => Math.round(button.getBoundingClientRect().height * 100) / 100
			),
			technicalDisclosure: rect(disclosure),
			technicalDisclosureElement: rect(disclosure),
			technicalDisclosureWithinMain: within(disclosure, main),
			technicalDisclosureSummary: rect(technical),
			technicalDisclosureSummaryHeight: technical
				? Math.round(technical.getBoundingClientRect().height * 100) / 100
				: null,
			technicalDisclosureSummaryStyle: styleFont(technical),
			bodyFontSize: parseFloat(getComputedStyle(document.body).fontSize),
			bodyFontStack: getComputedStyle(document.body).fontFamily
		};
	});
}

type InventorySemantics = {
	regionLabel: string | null;
	headerCheckboxLabel: string | null;
	sortButtonTitles: string[];
	firstRowHref: string | null;
	firstName: string | null;
	firstRowCheckboxLabel: string | null;
	rowCount: number;
	pagerLabel: string | null;
	pagerRange: string | null;
	paginationLabel: string | null;
};

async function readInventorySemantics(page: Page): Promise<InventorySemantics> {
	return page.evaluate(() => {
		const table = document.querySelector('table');
		const firstRow = table?.querySelector('tbody tr') ?? null;
		const firstLink = firstRow?.querySelector('a[href]') ?? null;
		const headerCheckbox = table?.querySelector('thead input[type="checkbox"]') ?? null;
		const firstRowCheckbox = firstRow?.querySelector('input[type="checkbox"]') ?? null;
		return {
			regionLabel: table?.closest('[role="region"]')?.getAttribute('aria-label') ?? null,
			headerCheckboxLabel: headerCheckbox?.getAttribute('aria-label') ?? null,
			sortButtonTitles: Array.from(table?.querySelectorAll('thead button') ?? []).map(
				(button) => button.getAttribute('title') ?? ''
			),
			firstRowHref: firstLink?.getAttribute('href') ?? null,
			firstName: firstLink?.textContent?.trim() ?? null,
			firstRowCheckboxLabel: firstRowCheckbox?.getAttribute('aria-label') ?? null,
			rowCount: table?.querySelectorAll('tbody tr').length ?? 0,
			pagerLabel:
				document.querySelector('[data-testid="pager-page-label"]')?.textContent?.trim() ?? null,
			pagerRange:
				document.querySelector('[data-testid="inventory-pager"] p')?.textContent?.trim() ?? null,
			paginationLabel:
				document.querySelector('nav[aria-label="Inventory pagination"]')?.getAttribute('aria-label') ??
				null
		};
	});
}

test.describe('Epic #1175 compact density measurements', () => {
	test.describe.configure({ timeout: 180_000 });

	test('measures inventory and detail geometry at 1440x900 and 1280x800', async ({ browser }) => {
		const results: Array<Record<string, unknown>> = [];

		for (const viewport of VIEWPORTS) {
			for (const theme of THEMES) {
				// A fresh context/page per iteration keeps init scripts, listeners
				// and routes from accumulating across fixture installs.
				const context = await browser.newContext();
				const page = await context.newPage();
				const fixture = createQualificationFixture();
				try {
					await fixture.install(page, { role: 'admin', theme, viewport });
					await gotoQualificationPage(page, '/');
					await page.evaluate((nextTheme) => {
						window.localStorage.setItem('chv-theme', nextTheme);
					}, theme);
					await page.reload();
					await waitForHydration(page);
					const inventory = await measureInventory(page);
					const detail = await measureInstanceDetail(page);
					results.push({
						viewport: `${viewport.width}x${viewport.height}`,
						theme,
						inventory,
						instanceDetail: detail
					});
				} finally {
					await context.close();
				}
			}
		}

		const output = {
			schema_version: 2,
			generatedAt: new Date().toISOString(),
			surface: 'Inventory (/vms) and Instance detail (/vms/vm-047)',
			fixture: 'ux16-qualification-fixtures: 120 instances / 4 hosts / deterministic states',
			browser: `Chromium ${browser.version()} (Playwright)`,
			themes: THEMES,
			viewports: VIEWPORTS.map((v) => `${v.width}x${v.height}`),
			measurements: results
		};

		const outDir = process.env.UX16_DENSITY_OUT;
		if (outDir) {
			fs.mkdirSync(outDir, { recursive: true });
			const filename = process.env.UX16_DENSITY_FILENAME ?? 'density.json';
			fs.writeFileSync(path.join(outDir, filename), `${JSON.stringify(output, null, 2)}\n`);
		}

		expect(results).toHaveLength(VIEWPORTS.length * THEMES.length);
		for (const entry of results) {
			const viewport = entry.viewport as string;
			const [expectedWidth, expectedHeight] = viewport.split('x').map(Number);
			const expectedTheme = entry.theme as string;
			const inventory = entry.inventory as Awaited<ReturnType<typeof measureInventory>>;
			const detail = entry.instanceDetail as Awaited<ReturnType<typeof measureInstanceDetail>>;

			expect(inventory.viewport.width).toBe(expectedWidth);
			expect(inventory.viewport.height).toBe(expectedHeight);
			expect(inventory.theme).toBe(expectedTheme);

			// Prove the bundled IBM Plex faces exist, loaded, and override the
			// generic fallback when rendered (not merely that a CSS stack name
			// or document.fonts.check() returns true).
			expect(inventory.fonts.loads.sans).toBeGreaterThan(0);
			expect(inventory.fonts.loads.mono400).toBeGreaterThan(0);
			expect(inventory.fonts.loads.mono500).toBeGreaterThan(0);
			expect(inventory.fonts.loads.mono600).toBeGreaterThan(0);
			expect(inventory.fonts.faces.sans.total).toBeGreaterThan(0);
			expect(inventory.fonts.faces.sans.loaded).toBeGreaterThan(0);
			expect(inventory.fonts.faces.sans.loadedWeights).toEqual(['400']);
			expect(inventory.fonts.faces.mono.total).toBeGreaterThan(0);
			expect(inventory.fonts.faces.mono.loaded).toBeGreaterThan(0);
			expect(inventory.fonts.faces.mono.loadedWeights).toEqual(['400', '500', '600']);
			expect(inventory.fonts.rendered.sans.fallbackPairDelta).toBeGreaterThan(0.1);
			expect(inventory.fonts.rendered.mono.fallbackPairDelta).toBeGreaterThan(0.1);
			expect(inventory.fonts.rendered.sans.usesBundledFamily).toBe(true);
			expect(inventory.fonts.rendered.mono.usesBundledFamily).toBe(true);
			expect(inventory.fonts.bodyFontStack).toContain('IBM Plex Sans Variable');

			expect(inventory.mainClipping.overflowY).toBe('auto');
			expect(inventory.table.headerTop).not.toBeNull();
			expect(inventory.table.headerTop!).toBeLessThanOrEqual(180);
			expect(inventory.table.rowHeight).toBeGreaterThan(0);
			expect(inventory.table.rowHeight!).toBeLessThanOrEqual(32.5);
			expect(inventory.table.cellFontSize).toBeGreaterThanOrEqual(13);
			expect(inventory.table.headerFontSize).toBeGreaterThanOrEqual(11);
			expect(inventory.pageTitle.style?.fontSize).toBeLessThanOrEqual(20);
			expect(inventory.table.lastFullyVisibleRowBottom).not.toBeNull();
			expect(inventory.table.lastFullyVisibleRowBottom!).toBeLessThanOrEqual(
				inventory.mainClipping.clip.bottom + 0.5
			);
			expect(inventory.table.lastVisibleRowBottom).not.toBeNull();
			expect(inventory.table.lastVisibleRowBottom!).toBeLessThanOrEqual(
				inventory.mainClipping.clip.bottom + inventory.table.rowHeight! + 0.5
			);
			if (viewport === '1440x900') {
				expect(inventory.table.fullyVisibleRows).toBeGreaterThanOrEqual(20);
			} else {
				expect(inventory.table.fullyVisibleRows).toBeGreaterThanOrEqual(17);
			}
			expect(inventory.controls.createButton?.height).toBeLessThanOrEqual(32.5);
			expect(inventory.controls.searchFilter?.height).toBeLessThanOrEqual(32.5);
			expect(inventory.controls.filterToggle?.height).toBeLessThanOrEqual(32.5);
			expect(inventory.controls.sortButton?.height).toBeLessThanOrEqual(32.5);
			expect(inventory.controls.metricHelp?.height).toBeLessThanOrEqual(24);
			expect(inventory.controls.contextToggle?.height).toBeLessThanOrEqual(32.5);

			expect(detail.viewport.width).toBe(expectedWidth);
			expect(detail.viewport.height).toBe(expectedHeight);
			expect(detail.theme).toBe(expectedTheme);
			expect(detail.heading.rect).not.toBeNull();
			expect(detail.heading.style?.fontSize).toBeGreaterThan(0);
			expect(detail.heading.style!.fontSize).toBeLessThanOrEqual(20);
			expect(detail.heading.withinMain).toBe(true);
			expect(detail.headerContainer).not.toBeNull();
			expect(detail.headerWithinMain).toBe(true);
			expect(detail.resourceHeaderWithinMain).toBe(true);
			expect(detail.actionButtonHeights.length).toBeGreaterThan(0);
			for (const height of detail.actionButtonHeights) {
				expect(height).toBeGreaterThan(0);
				expect(height).toBeLessThanOrEqual(32.5);
			}
			for (const button of detail.actionButtons) {
				expect(button.rect).not.toBeNull();
				expect(button.withinMain).toBe(true);
			}
			expect(detail.technicalDisclosure).not.toBeNull();
			expect(detail.technicalDisclosure!.width).toBeGreaterThan(0);
			expect(detail.technicalDisclosure!.height).toBeGreaterThan(0);
			expect(detail.technicalDisclosureWithinMain).toBe(true);
			expect(detail.technicalDisclosureSummary).not.toBeNull();
			expect(detail.technicalDisclosureSummary!.width).toBeGreaterThan(0);
			expect(detail.technicalDisclosureSummary!.height).toBeGreaterThan(0);
			expect(detail.technicalDisclosureSummary!.height).toBeLessThanOrEqual(32.5);
			expect(detail.technicalDisclosure!.height).toBeGreaterThanOrEqual(
				detail.technicalDisclosureSummary!.height!
			);
			expect(detail.technicalDisclosure!.height).toBeLessThanOrEqual(36);
			expect(detail.bodyFontSize).toBe(14);
		}
	});

	test('expands touch targets to 40px under a coarse pointer while preserving data and ARIA semantics', async ({
		browser
	}) => {
		const context = await browser.newContext({
			viewport: { width: 1280, height: 800 },
			hasTouch: true
		});
		const page = await context.newPage();
		const fixture = createQualificationFixture();
		const expectNoPageOverflow = async (label: string) => {
			const metrics = await page.evaluate(() => ({
				docScroll: document.documentElement.scrollWidth,
				docClient: document.documentElement.clientWidth,
				bodyScroll: document.body.scrollWidth,
				windowWidth: window.innerWidth
			}));
			expect(
				metrics.docScroll,
				`${label}: document scrollWidth ${metrics.docScroll} exceeded clientWidth ${metrics.docClient}`
			).toBeLessThanOrEqual(metrics.docClient + 1);
			expect(
				metrics.bodyScroll,
				`${label}: body scrollWidth ${metrics.bodyScroll} exceeded viewport ${metrics.windowWidth}`
			).toBeLessThanOrEqual(metrics.windowWidth + 1);
		};
		try {
			await fixture.install(page, {
				role: 'admin',
				theme: 'light',
				viewport: { width: 1280, height: 800 }
			});
			await gotoQualificationPage(page, '/vms');
			await expect(page.getByTestId('pager-page-label')).toBeVisible();

			const targetMetrics = async (selectors: string[]) =>
				page.evaluate((wanted) => {
					const visible = (el: Element) => {
						const style = getComputedStyle(el);
						if (style.display === 'none' || style.visibility === 'hidden') return false;
						const check = (
							el as Element & {
								checkVisibility?: (options?: Record<string, boolean>) => boolean;
							}
						).checkVisibility;
						if (
							typeof check === 'function' &&
							!check.call(el, {
								visibilityProperty: true,
								opacityProperty: true,
								contentVisibilityAuto: true
							})
						) {
							return false;
						}
						const rect = el.getBoundingClientRect();
						return rect.width > 0 && rect.height > 0;
					};
					const measure = (selector: string) => {
						const elements = Array.from(document.querySelectorAll(selector)).filter(visible);
						if (elements.length === 0) return null;
						const rects = elements.map((element) => element.getBoundingClientRect());
						return {
							count: rects.length,
							minWidth: Math.round(Math.min(...rects.map((rect) => rect.width)) * 100) / 100,
							minHeight: Math.round(Math.min(...rects.map((rect) => rect.height)) * 100) / 100
						};
					};
					return {
						coarsePointer: matchMedia('(pointer: coarse)').matches,
						viewport: { width: window.innerWidth, height: window.innerHeight },
						targets: Object.fromEntries(wanted.map((selector) => [selector, measure(selector)]))
					};
				}, selectors);

			const expectTargets = async (selectors: string[]) => {
				const result = await targetMetrics(selectors);
				expect(result.coarsePointer).toBe(true);
				for (const selector of selectors) {
					const target = result.targets[selector];
					expect(target, selector).not.toBeNull();
					expect(target!.count, `${selector} count`).toBeGreaterThan(0);
					expect(target!.minWidth, `${selector} min width`).toBeGreaterThanOrEqual(39.5);
					expect(target!.minHeight, `${selector} min height`).toBeGreaterThanOrEqual(39.5);
				}
			};

			const expectNoOverlap = async (selector: string) => {
				const overlaps = await page.evaluate((wanted) => {
					type Box = { left: number; top: number; right: number; bottom: number };
					const intersect = (a: Box, b: Box): Box => ({
						left: Math.max(a.left, b.left),
						top: Math.max(a.top, b.top),
						right: Math.min(a.right, b.right),
						bottom: Math.min(a.bottom, b.bottom)
					});
					const visibleBox = (el: Element): Box | null => {
						const style = getComputedStyle(el);
						if (style.display === 'none' || style.visibility === 'hidden') return null;
						const check = (
							el as Element & {
								checkVisibility?: (options?: Record<string, boolean>) => boolean;
							}
						).checkVisibility;
						if (
							typeof check === 'function' &&
							!check.call(el, {
								visibilityProperty: true,
								opacityProperty: true,
								contentVisibilityAuto: true
							})
						) {
							return null;
						}
						const rect = el.getBoundingClientRect();
						if (rect.width <= 0 || rect.height <= 0) return null;
						let box: Box = {
							left: Math.max(0, rect.left),
							top: Math.max(0, rect.top),
							right: Math.min(window.innerWidth, rect.right),
							bottom: Math.min(window.innerHeight, rect.bottom)
						};
						if (style.position === 'fixed') return box;
						let parent = el.parentElement;
						while (parent) {
							const parentStyle = getComputedStyle(parent);
							const clipsX = parentStyle.overflowX !== 'visible';
							const clipsY = parentStyle.overflowY !== 'visible';
							if (clipsX || clipsY) {
								const p = parent.getBoundingClientRect();
								const clip: Box = {
									left: clipsX ? p.left + parent.clientLeft : -Infinity,
									top: clipsY ? p.top + parent.clientTop : -Infinity,
									right: clipsX ? p.left + parent.clientLeft + parent.clientWidth : Infinity,
									bottom: clipsY ? p.top + parent.clientTop + parent.clientHeight : Infinity
								};
								box = intersect(box, clip);
							}
							parent = parent.parentElement;
						}
						return box.right - box.left > 0.5 && box.bottom - box.top > 0.5 ? box : null;
					};
					const elements = Array.from(document.querySelectorAll(wanted))
						.map((element) => ({ element, box: visibleBox(element) }))
						.filter((entry): entry is { element: Element; box: Box } => entry.box !== null);
					const conflicts: Array<{ a: string; b: string; width: number; height: number }> = [];
					for (let i = 0; i < elements.length; i += 1) {
						for (let j = i + 1; j < elements.length; j += 1) {
							const left = elements[i].element;
							const right = elements[j].element;
							if (left.contains(right) || right.contains(left)) continue;
							const a = elements[i].box;
							const b = elements[j].box;
							const overlapWidth = Math.min(a.right, b.right) - Math.max(a.left, b.left);
							const overlapHeight = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
							if (overlapWidth > 0.5 && overlapHeight > 0.5) {
								conflicts.push({
									a: `${left.tagName}.${left.getAttribute('class') ?? ''}`,
									b: `${right.tagName}.${right.getAttribute('class') ?? ''}`,
									width: Math.round(overlapWidth * 100) / 100,
									height: Math.round(overlapHeight * 100) / 100
								});
							}
						}
					}
					return conflicts;
				}, selector);
				expect(overlaps, `Overlapping interactive targets for ${selector}`).toEqual([]);
			};

			const expectShortNameTarget = async (targetSelector: string, labelSelector?: string) => {
				const measurement = await page.evaluate(
					({ targetSelector: selector, labelSelector: label }) => {
						const visible = (el: Element) => {
							const style = getComputedStyle(el);
							if (style.display === 'none' || style.visibility === 'hidden') return false;
							const check = (
								el as Element & {
									checkVisibility?: (options?: Record<string, boolean>) => boolean;
								}
							).checkVisibility;
							if (
								typeof check === 'function' &&
								!check.call(el, {
									visibilityProperty: true,
									opacityProperty: true,
									contentVisibilityAuto: true
								})
							) {
								return false;
							}
							const rect = el.getBoundingClientRect();
							return rect.width > 0 && rect.height > 0;
						};
						const target = Array.from(document.querySelectorAll(selector)).find(visible);
						if (!target) return null;
						const labelNode = label ? target.querySelector(label) : target;
						if (!labelNode) return null;
						const previous = labelNode.textContent;
						labelNode.textContent = 'x';
						const rect = target.getBoundingClientRect();
						labelNode.textContent = previous;
						return { width: rect.width, height: rect.height };
					},
					{ targetSelector, labelSelector }
				);
				expect(measurement, `short-name target ${targetSelector}`).not.toBeNull();
				expect(measurement!.width, `${targetSelector} short-name width`).toBeGreaterThanOrEqual(39.5);
				expect(measurement!.height, `${targetSelector} short-name height`).toBeGreaterThanOrEqual(39.5);
			};

			const initialSemantics = await readInventorySemantics(page);
			expect(initialSemantics).toMatchObject({
				regionLabel: 'Inventory table',
				headerCheckboxLabel: 'Select all instances on this page',
				firstRowHref: '/vms/vm-001',
				firstName: 'service-001',
				firstRowCheckboxLabel: 'Select service-001 (vm-001)',
				rowCount: 50,
				pagerLabel: 'Page 1 of 3',
				pagerRange: 'Showing 1–50 of 120',
				paginationLabel: 'Inventory pagination'
			});
			expect(initialSemantics.sortButtonTitles).toEqual([
				'Sort by Instance',
				'Sort by Host',
				'Sort by Power state',
				'Sort by Health',
				'Sort by vCPUs',
				'Sort by Allocated memory',
				'Sort by Last task'
			]);

			await expectTargets([
				'.inventory-page > header .btn',
				'.nav-toggle-button',
				'.command-search-trigger',
				'.update-refresh',
				'.shell-sidebar .app-nav__search',
				'.shell-sidebar .app-nav__search input',
				'.shell-sidebar .sidebar-nav-link',
				'.shell-sidebar .sidebar-group-toggle',
				'.shell-sidebar .sidebar-icon-button',
				'.shell-sidebar .app-nav__section-toggle',
				'.shell-sidebar .app-nav__host-toggle',
				'.shell-sidebar .app-nav__host-link',
				'.shell-sidebar .app-nav__instance-link',
				'.shell-sidebar .app-nav__instance-action',
				'.shell-sidebar .app-nav__infrastructure-link',
				'.primary-filter .filter-input',
				'.filter-toggle',
				'.inventory-metric-help',
				'.inventory-sort-button',
				'.inventory-context summary',
				'thead .inventory-checkbox-hit',
				'tbody .inventory-checkbox-hit',
				'tbody tr',
				'.inventory-row a',
				'.pager-button',
				'.task-tray-toggle'
			]);
			await expectNoOverlap('main#shell-main button, main#shell-main a[href], main#shell-main input, main#shell-main select, main#shell-main summary');
			await expectNoOverlap('.shell-sidebar button, .shell-sidebar a[href], .shell-sidebar input');
			await expectShortNameTarget('.shell-sidebar .app-nav__instance-link', 'span.truncate');
			await expectShortNameTarget('tbody .inventory-row a');

			// Filter toolbar and expanded filter fields/chips remain usable and
			// keep the same filter semantics after navigating with a selection.
			await page.locator('.filter-toggle').click();
			await expect(page.getByTestId('filter-content')).toBeVisible();
			await expectTargets([
				'.filter-content .filter-select',
				'.filter-content .filter-input'
			]);
			await page.locator('.filter-content select').first().selectOption('running');
			await page.waitForURL(/powerState=running/);
			await expect(page.getByTestId('pager-page-label')).toBeVisible();
			await expect(page.locator('.chip-remove')).toHaveAttribute(
				'aria-label',
				'Remove Power filter'
			);
			await expect(page.locator('.chip-remove')).toBeVisible();
			await expect(page.locator('.clear-all-btn')).toBeVisible();
			await expectTargets(['.chip-remove', '.clear-all-btn']);
			const filteredSemantics = await readInventorySemantics(page);
			expect(filteredSemantics).toMatchObject({
				regionLabel: 'Inventory table',
				headerCheckboxLabel: 'Select all instances on this page',
				paginationLabel: 'Inventory pagination'
			});
			expect(filteredSemantics.rowCount).toBeGreaterThan(0);
			expect(filteredSemantics.firstRowHref).toMatch(/^\/vms\/vm-\d+$/);
			expect(filteredSemantics.pagerRange).toMatch(/^Showing 1–\d+ of \d+$/);
			await expectNoOverlap('main#shell-main button, main#shell-main a[href], main#shell-main input, main#shell-main select, main#shell-main summary');
			await page.locator('.clear-all-btn').click();
			await expect(page).toHaveURL(/\/vms$/);
			await expect(page.getByTestId('pager-page-label')).toHaveText('Page 1 of 3');

			// Row checkbox hit area still toggles the underlying checkbox and
			// exposes the same selection semantics/bulk controls.
			const firstRowCheckbox = page.locator('tbody .inventory-checkbox-hit input').first();
			await page.locator('tbody .inventory-checkbox-hit').first().click();
			await expect(firstRowCheckbox).toBeChecked();
			await expect(page.locator('[data-testid="bulk-action-bar"]')).toBeVisible();
			await expect(page.locator('[data-testid="bulk-selected-count"]')).toHaveText(
				'1 instance selected on this page'
			);
			await expectTargets([
				'[data-testid="bulk-clear-selection"]',
				'[data-testid="bulk-start-button"]',
				'[data-testid="bulk-shutdown-button"]'
			]);
			await page.locator('[data-testid="bulk-clear-selection"]').click();
			await expect(firstRowCheckbox).not.toBeChecked();

			// Instance detail surface: breadcrumb, tabs, lifecycle actions, More
			// menu, support rail, copy/property/details/timeline controls all
			// expand to 40px and remain semantically addressable.
			await gotoQualificationPage(page, '/vms/vm-047');
			await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
			await expect(page.getByRole('group', { name: 'Instance actions' })).toBeVisible();
			await expect(page.getByRole('navigation', { name: 'Detail sections' })).toBeVisible();
			await expect(page.locator('.resource-detail-parent')).toHaveAttribute('href', '/vms');
			await expectNoPageOverflow('detail surface at coarse pointer');
			await expectTargets([
				'.resource-detail-parent',
				'.detail-tabs__link',
				'.action-button',
				'.support-toggle',
				'.support-rail-tab',
				'.copyable-id__button',
				'.property-link',
				'.expert-disclosure__summary',
				'.cell-link',
				'[data-testid="task-timeline-link"]'
			]);
			await expectNoOverlap(
				'main#shell-main button, main#shell-main a[href], main#shell-main input, main#shell-main select, main#shell-main summary'
			);
			await page.locator('.more-button').click();
			await expect(
				page.getByRole('menu', { name: /More actions for checkout-api-047/ })
			).toBeVisible();
			await expectTargets(['.menu-item']);
			await expectNoOverlap('.more-menu .menu-item');
			await page.keyboard.press('Escape');
			await expect(page.locator('.more-menu')).toHaveCount(0);
			await gotoQualificationPage(page, '/vms');
			await expect(page.getByTestId('pager-page-label')).toBeVisible();

			// Task tray controls expand to 40px and stay separable.
			await page.getByTestId('task-tray-toggle').click();
			await expect(page.getByTestId('task-tray-panel')).toBeVisible();
			await expectTargets(['.task-tray-toggle', '.task-tray-refresh']);
			await expectNoOverlap('.task-tray button, .task-tray a[href]');

			// Collapsed navigation trigger/drawer links and footer controls.
			await page.locator('.nav-toggle-button').click();
			await expect(page.locator('.collapsed-nav-trigger')).toBeVisible();
			await expectTargets(['.collapsed-nav-trigger']);
			await expect(page.locator('aside.shell-sidebar')).toHaveCount(0);
			expect(
				await page.locator('.collapsed-nav-trigger').getAttribute('aria-controls')
			).toBeNull();
			await page.locator('.collapsed-nav-trigger').click();
			await expect(page.locator('.navigation-drawer-close')).toBeVisible();
			const drawerState = await page.evaluate(() => {
				const idCounts = new Map<string, number>();
				for (const node of document.querySelectorAll('[id]')) {
					idCounts.set(node.id, (idCounts.get(node.id) ?? 0) + 1);
				}
				const duplicateIds = Array.from(idCounts)
					.filter(([, count]) => count > 1)
					.map(([id]) => id);
				const drawer = document.querySelector('.navigation-drawer');
				const controls = Array.from(document.querySelectorAll('[aria-controls]'));
				const unresolvedControls: string[] = [];
				const unresolvedDrawerControls: string[] = [];
				for (const control of controls) {
					const id = control.getAttribute('aria-controls');
					if (!id) continue;
					const target = document.getElementById(id);
					if (!target) unresolvedControls.push(id);
					if (drawer?.contains(control) && (!target || !drawer.contains(target))) {
						unresolvedDrawerControls.push(id);
					}
				}
				const trigger = document.querySelector('.collapsed-nav-trigger');
				const triggerControls = trigger?.getAttribute('aria-controls') ?? null;
				const triggerTarget = triggerControls ? document.getElementById(triggerControls) : null;
				return {
					duplicateIds,
					controlCount: controls.length,
					unresolvedControls,
					unresolvedDrawerControls,
					triggerControls,
					triggerTargetIsDrawer: Boolean(drawer && triggerTarget === drawer)
				};
			});
			expect(drawerState.duplicateIds).toEqual([]);
			expect(drawerState.controlCount).toBeGreaterThan(0);
			expect(drawerState.unresolvedControls).toEqual([]);
			expect(drawerState.unresolvedDrawerControls).toEqual([]);
			expect(drawerState.triggerControls).toBe('collapsed-navigation-drawer');
			expect(drawerState.triggerTargetIsDrawer).toBe(true);
			await expectTargets([
				'.navigation-drawer-close',
				'.navigation-drawer .app-nav__search',
				'.navigation-drawer .app-nav__search input',
				'.navigation-drawer .sidebar-nav-link',
				'.navigation-drawer .sidebar-group-toggle',
				'.navigation-drawer .sidebar-icon-button',
				'.navigation-drawer .app-nav__host-toggle',
				'.navigation-drawer .app-nav__host-link',
				'.navigation-drawer .app-nav__instance-link',
				'.navigation-drawer .app-nav__instance-action',
				'.navigation-drawer .app-nav__infrastructure-link'
			]);
			await expectNoOverlap(
				'.navigation-drawer button, .navigation-drawer a[href], .navigation-drawer input'
			);
			await page.locator('.navigation-drawer-close').click();
			await expect(page.locator('.navigation-drawer-close')).toHaveCount(0);

			// Dashboard controls expand to 40px, including the customize
			// disclosure and its panel toggles.
			await gotoQualificationPage(page, '/');
			await expect(page.getByTestId('overview-metric-hosts')).toBeVisible();
			await expectNoPageOverflow('dashboard at coarse pointer');
			await expectTargets(['.overview-metric__help', '.panel-icon-button']);
			await page.locator('.dashboard-customize summary').click();
			await expect(page.locator('.dashboard-panel-bar')).toBeVisible();
			await expectTargets(['.dashboard-customize summary', '.dashboard-panel-bar button']);
			await expectNoOverlap('.dashboard-panel-bar button');
			await page.locator('.dashboard-customize summary').click();

			// Snippet-rendered inventory tables (host detail) share the coarse
			// pointer link target rule across the snippet scope boundary.
			await gotoQualificationPage(page, '/nodes/node-1');
			await expect(page.getByRole('heading', { name: 'hv-01' })).toBeVisible();
			await expect(page.locator('.inventory-row .cell-link').first()).toBeVisible();
			await expectNoPageOverflow('host detail at coarse pointer');
			await expectTargets(['.inventory-row .cell-link']);
			await expectNoOverlap(
				'main#shell-main button, main#shell-main a[href], main#shell-main input, main#shell-main select, main#shell-main summary'
			);

			// Architecture detail and canvas workflow controls expand to 40px
			// while preserving the drift guidance/row disclosures and inspector
			// field sizing.
			await gotoQualificationPage(page, '/architectures/arch-qual');
			await expect(page.getByTestId('architecture-detail-page')).toBeVisible();
			await expect(page.getByTestId('canvas-shell')).toBeVisible();
			await expectNoPageOverflow('architecture detail at coarse pointer');
			await expectTargets([
				'.back-link',
				'.header-help',
				'.runs-link',
				'.tab',
				'.step-button',
				'.step-help',
				'.alt-link',
				'.palette-item',
				'.svelte-flow__controls-button'
			]);
			await page.getByTestId('palette-tile-host').click();
			await expect(page.getByTestId('canvas-inspector')).toBeVisible();
			await expectTargets([
				'[data-testid="canvas-inspector-close"]',
				'.chv-fields-grid input',
				'.chv-fields-grid select'
			]);
			await page.getByTestId('canvas-inspector-close').click();
			await expect(page.getByTestId('canvas-inspector')).toHaveCount(0);
			await page.getByTestId('tab-drift').click();
			await expect(page.getByTestId('drift-report-panel')).toBeVisible();
			await expect(page.getByTestId('drift-finding-row')).toHaveCount(2);
			await expectTargets(['.details summary', '.row-guidance summary']);

			// 1280x800 at 200% browser zoom is 640x400 CSS px at 2x DPR with coarse
			// touch: no page-level overflow and touch targets/ARIA semantics stay valid.
			await page.setViewportSize({ width: 640, height: 400 });
			const client = await context.newCDPSession(page);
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

			for (const route of ['/', '/vms', '/vms/vm-047']) {
				await gotoQualificationPage(page, route);
				await expect(page.locator('main#shell-main')).toBeVisible();
				await expectNoPageOverflow(`${route} at 640x400 CSS px (1280x800 at 200% zoom / 2x DPR)`);
				if (route === '/vms') {
					await expectTargets([
						'.shell-mobile-nav .menu-button',
						'.inventory-page > header .btn',
						'.command-search-trigger',
						'.primary-filter .filter-input',
						'.filter-toggle',
						'.inventory-sort-button',
						'.inventory-row a',
						'tbody .inventory-checkbox-hit',
						'.pager-button',
						'.task-tray-toggle'
					]);
					const zoomedSemantics = await readInventorySemantics(page);
					expect(zoomedSemantics).toMatchObject({
						regionLabel: 'Inventory table',
						headerCheckboxLabel: 'Select all instances on this page',
						firstRowHref: '/vms/vm-001',
						firstName: 'service-001',
						firstRowCheckboxLabel: 'Select service-001 (vm-001)',
						rowCount: 50,
						pagerLabel: 'Page 1 of 3',
						pagerRange: 'Showing 1–50 of 120'
					});
					await page.locator('.shell-mobile-nav .menu-button').click();
					await expect(page.locator('#mobile-nav-menu')).toBeVisible();
					await expectTargets([
						'.shell-mobile-nav .menu-button',
						'.menu-close',
						'.menu-nav .nav-item',
						'.logout-button'
					]);
					await page.locator('.menu-close').click();
					await expect(page.locator('#mobile-nav-menu')).toBeHidden();
				} else if (route === '/vms/vm-047') {
					await expect(page.getByRole('heading', { name: 'checkout-api-047' })).toBeVisible();
					await expect(page.getByRole('group', { name: 'Instance actions' })).toBeVisible();
					await expect(page.getByRole('navigation', { name: 'Detail sections' })).toBeVisible();
					await expectTargets([
						'.resource-detail-parent',
						'.detail-tabs__link',
						'.action-button',
						'.support-toggle',
						'.support-rail-tab',
						'.copyable-id__button',
						'.property-link',
						'.expert-disclosure__summary',
						'.cell-link',
						'[data-testid="task-timeline-link"]'
					]);
					await expectNoOverlap(
						'main#shell-main button, main#shell-main a[href], main#shell-main input, main#shell-main select, main#shell-main summary'
					);
				}
			}
			await client.send('Emulation.clearDeviceMetricsOverride');
		} finally {
			await context.close();
		}
	});
});
