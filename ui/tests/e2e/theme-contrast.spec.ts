import { test, expect, type Locator, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import {
	loginAsAdmin,
	mockApiResponse,
	mockImages,
	mockNetworks,
	mockVms,
	setupCommonMocks,
	waitForHydration
} from './helpers';

type Theme = 'light' | 'dark';

const THEMES: Theme[] = ['light', 'dark'];
const VIEWPORTS = [
	{ name: 'desktop', width: 1440, height: 900 },
	{ name: 'mobile', width: 390, height: 844 }
] as const;

async function seedTheme(page: Page, theme: Theme) {
	await page.addInitScript((value) => {
		try {
			window.localStorage.setItem('chv-theme', value);
		} catch {
			// Storage may be unavailable in opaque origins; ignore for setup.
		}
	}, theme);
}

async function mockInventoryPages(page: Page) {
	await setupCommonMocks(page);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await mockApiResponse(page, '**/v1/vms', mockVms);
}

interface ContrastReading {
	foreground: string;
	background: string;
	ratio: number;
	bgLuminance: number;
	borderColor?: string;
	borderRatio?: number;
	borderWidth?: number;
}

async function measureContrast(
	locator: Locator,
	options: { border?: 'top' | 'left' | 'right' | 'bottom' } = {}
): Promise<ContrastReading> {
	return locator.evaluate((element, opts) => {
		type Rgba = [number, number, number, number];

		function parseColor(value: string): Rgba {
			const rgb = value.match(/rgba?\(([^)]+)\)/);
			if (rgb) {
				const parts = rgb[1]
					.split(/[,\s/]+/)
					.filter(Boolean)
					.map(Number);
				return [parts[0], parts[1], parts[2], parts[3] ?? 1];
			}
			const srgb = value.match(/^color\(srgb\s+([^)]+)\)/);
			if (srgb) {
				const parts = srgb[1]
					.split(/[\s/]+/)
					.filter(Boolean)
					.map(Number);
				return [parts[0] * 255, parts[1] * 255, parts[2] * 255, parts[3] ?? 1];
			}
			throw new Error(`Unsupported computed color: ${value}`);
		}

		function blend(foreground: Rgba, background: Rgba): Rgba {
			const alpha = foreground[3];
			return [
				foreground[0] * alpha + background[0] * (1 - alpha),
				foreground[1] * alpha + background[1] * (1 - alpha),
				foreground[2] * alpha + background[2] * (1 - alpha),
				1
			];
		}

		function effectiveBackground(node: Element): Rgba {
			const layers: Rgba[] = [];
			let current: Element | null = node;
			while (current) {
				const parsed = parseColor(getComputedStyle(current).backgroundColor);
				if (parsed[3] > 0) layers.push(parsed);
				if (parsed[3] >= 0.999) break;
				current = current.parentElement;
			}
			if (layers.length === 0 || layers[layers.length - 1][3] < 0.999) {
				layers.push([255, 255, 255, 1]);
			}
			let result = layers[layers.length - 1];
			for (let index = layers.length - 2; index >= 0; index -= 1) {
				result = blend(layers[index], result);
			}
			return result;
		}

		function luminance(color: Rgba): number {
			const channel = (value: number) => {
				const normalized = value / 255;
				return normalized <= 0.03928
					? normalized / 12.92
					: ((normalized + 0.055) / 1.055) ** 2.4;
			};
			const r = channel(color[0]);
			const g = channel(color[1]);
			const b = channel(color[2]);
			return 0.2126 * r + 0.7152 * g + 0.0722 * b;
		}

		function contrast(a: Rgba, b: Rgba): number {
			const [lighter, darker] = [luminance(a), luminance(b)].sort((x, y) => y - x);
			return (lighter + 0.05) / (darker + 0.05);
		}

		function toCss(color: Rgba): string {
			return `rgb(${color.slice(0, 3).map((v) => Math.round(v)).join(', ')})`;
		}

		const style = getComputedStyle(element);
		const background = effectiveBackground(element);
		const rawForeground = parseColor(style.color);
		const foreground =
			rawForeground[3] >= 0.999 ? rawForeground : blend(rawForeground, background);
		const reading: ContrastReading = {
			foreground: toCss(foreground),
			background: toCss(background),
			ratio: contrast(foreground, background),
			bgLuminance: luminance(background)
		};

		if (opts.border) {
			const borderColor = parseColor(style[`border${opts.border[0].toUpperCase()}${opts.border.slice(1)}Color` as keyof CSSStyleDeclaration] as string);
			const borderWidth = Number.parseFloat(
				style[`border${opts.border[0].toUpperCase()}${opts.border.slice(1)}Width` as keyof CSSStyleDeclaration] as string
			);
			if (borderWidth > 0 && borderColor[3] > 0) {
				const solidBorder =
					borderColor[3] >= 0.999 ? borderColor : blend(borderColor, background);
				reading.borderColor = toCss(solidBorder);
				reading.borderRatio = contrast(solidBorder, background);
				reading.borderWidth = borderWidth;
			}
		}

		return reading;
	}, options);
}

async function expectTextContrast(locator: Locator, minimum: number, label: string) {
	await expect(locator, `${label} should be visible`).toBeVisible();
	const reading = await measureContrast(locator);
	expect(
		reading.ratio,
		`${label} (${reading.foreground} on ${reading.background})`
	).toBeGreaterThanOrEqual(minimum);
	return reading;
}

async function expectBorderContrast(
	locator: Locator,
	side: 'top' | 'left' | 'right' | 'bottom',
	minimum: number,
	label: string
) {
	const reading = await measureContrast(locator, { border: side });
	expect(reading.borderWidth, `${label} should have a visible ${side} border`).toBeGreaterThan(0);
	expect(
		reading.borderRatio,
		`${label} border (${reading.borderColor} on ${reading.background})`
	).toBeGreaterThanOrEqual(minimum);
	return reading;
}

function evidenceDir(): string | null {
	const configured = process.env.UX02_EVIDENCE_DIR;
	return configured ? resolve(configured) : null;
}

async function captureEvidence(page: Page, filename: string) {
	const dir = evidenceDir();
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	await page.screenshot({ path: resolve(dir, filename), fullPage: false });
}

async function expectNoColorContrastAxeViolations(page: Page, context: string) {
	// This slice owns theme color contrast. Other axe rules (document titles,
	// pointer-only topology labels, nested nav actions) are pre-existing shell
	// issues outside the theme-token change and are tracked separately.
	const results = await new AxeBuilder({ page })
		.withRules(['color-contrast'])
		.analyze();
	const blocking = results.violations.filter(
		(violation) => violation.impact === 'serious' || violation.impact === 'critical'
	);
	expect(
		blocking.map((violation) => ({
			id: violation.id,
			impact: violation.impact,
			help: violation.help,
			targets: violation.nodes.map((node) => node.target.join(' '))
		})),
		`${context}: ${blocking.length} serious/critical axe color-contrast violation(s)`
	).toEqual([]);
}

async function settleThemeTransition(page: Page) {
	await page.waitForTimeout(280);
}

test.describe('Theme persistence and system preference', () => {
	test('toggle updates the document theme, persists across reload, and uses sidebar tokens', async ({
		page
	}) => {
		await loginAsAdmin(page);
		await mockInventoryPages(page);
		await page.goto('/');
		await waitForHydration(page);

		await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
		await page.getByRole('button', { name: 'Toggle theme' }).click();
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
		expect(await page.evaluate(() => localStorage.getItem('chv-theme'))).toBe('dark');

		await page.reload();
		await waitForHydration(page);
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');

		await page.getByRole('button', { name: 'Toggle theme' }).click();
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
		expect(await page.evaluate(() => localStorage.getItem('chv-theme'))).toBe('light');
	});

	test('follows system color scheme until the user makes an explicit choice', async ({
		page
	}) => {
		await loginAsAdmin(page);
		await mockInventoryPages(page);
		await page.emulateMedia({ colorScheme: 'dark' });
		await page.goto('/');
		await waitForHydration(page);
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');

		await page.emulateMedia({ colorScheme: 'light' });
		await page.waitForFunction(() => document.documentElement.dataset.theme === 'light');

		await page.getByRole('button', { name: 'Toggle theme' }).click();
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');

		// Once explicitly chosen, later OS preference changes must not override it.
		await page.emulateMedia({ colorScheme: 'light' });
		await page.waitForTimeout(150);
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
		expect(await page.evaluate(() => localStorage.getItem('chv-theme'))).toBe('dark');
	});

	test('explicit stored light theme wins over a dark system preference', async ({ page }) => {
		await loginAsAdmin(page);
		await mockInventoryPages(page);
		await seedTheme(page, 'light');
		await page.emulateMedia({ colorScheme: 'dark' });
		await page.goto('/');
		await waitForHydration(page);
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	});
});

test.describe('Computed navigation and content contrast', () => {
	for (const theme of THEMES) {
		test(`${theme} theme meets contrast thresholds on desktop and mobile`, async ({ page }) => {
			await loginAsAdmin(page);
			await mockInventoryPages(page);
			await seedTheme(page, theme);

			// Desktop: populated inventory page (shell sidebar + filter bar + status badges).
			await page.setViewportSize({ width: 1440, height: 900 });
			await page.goto('/vms');
			await waitForHydration(page);
			await expect(page.getByRole('link', { name: 'web-server' }).first()).toBeVisible();
			await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
			await settleThemeTransition(page);

			const inactiveLink = page
				.locator('aside.shell-sidebar .sidebar-nav-link:not([aria-current="page"])')
				.first();
			const inactiveReading = await expectTextContrast(inactiveLink, 4.5, 'desktop sidebar link');
			expect(inactiveReading.bgLuminance).toBeLessThan(0.1);

			await inactiveLink.hover();
			await page.waitForTimeout(180);
			const hoverReading = await expectTextContrast(
				inactiveLink,
				4.5,
				'desktop sidebar link hover'
			);
			expect(hoverReading.background).not.toBe(inactiveReading.background);
			expect(hoverReading.bgLuminance).toBeLessThan(0.1);

			const activeLink = page.locator('aside.shell-sidebar [aria-current="page"]').first();
			const activeReading = await expectTextContrast(activeLink, 4.5, 'desktop sidebar active link');
			expect(activeReading.background).not.toBe(inactiveReading.background);
			await expectBorderContrast(activeLink, 'left', 3, 'desktop sidebar active indicator');

			await expectTextContrast(
				page.locator('aside.shell-sidebar .sidebar-section-label').first(),
				4.5,
				'desktop sidebar section label'
			);

			const iconButton = page.locator('aside.shell-sidebar .sidebar-icon-button').first();
			await expectTextContrast(iconButton, 4.5, 'desktop sidebar icon button');
			await expectBorderContrast(iconButton, 'top', 3, 'desktop sidebar icon button');

			await expectTextContrast(page.locator('main#shell-main h1').first(), 4.5, 'page heading');
			await expectTextContrast(
				page.locator('main#shell-main header p').first(),
				4.5,
				'page description'
			);
			await expectTextContrast(
				page.locator('main#shell-main .filter-input').first(),
				4.5,
				'filter input text'
			);
			await expectBorderContrast(
				page.locator('main#shell-main .filter-input').first(),
				'top',
				3,
				'filter input boundary'
			);
			await expectTextContrast(
				page.getByText('Operational', { exact: true }).first(),
				4.5,
				'status badge'
			);

			await captureEvidence(page, `${theme}-desktop-navigation.png`);

			// Mobile: open navigation drawer and measure the same sidebar roles.
			await page.setViewportSize({ width: 390, height: 844 });
			await page.goto('/');
			await waitForHydration(page);
			await page.getByRole('button', { name: 'Open menu' }).click();
			const mobileMenu = page.locator('nav#mobile-nav-menu');
			await expect(mobileMenu).toBeVisible();
			await settleThemeTransition(page);

			const mobileInactive = mobileMenu.locator('.nav-item:not(.active)').first();
			const mobileInactiveReading = await expectTextContrast(
				mobileInactive,
				4.5,
				'mobile nav inactive link'
			);
			expect(mobileInactiveReading.bgLuminance).toBeLessThan(0.1);

			await mobileInactive.hover();
			await page.waitForTimeout(180);
			const mobileHoverReading = await expectTextContrast(
				mobileInactive,
				4.5,
				'mobile nav hover link'
			);
			expect(mobileHoverReading.background).not.toBe(mobileInactiveReading.background);
			expect(mobileHoverReading.bgLuminance).toBeLessThan(0.1);

			await expectTextContrast(
				mobileMenu.locator('.nav-item.active').first(),
				4.5,
				'mobile nav active link'
			);
			await expectTextContrast(
				mobileMenu.locator('.logo-text').first(),
				4.5,
				'mobile nav logo text'
			);
			await expectTextContrast(
				mobileMenu.locator('.logo-subtitle').first(),
				4.5,
				'mobile nav logo subtitle'
			);
			await expectTextContrast(
				mobileMenu.locator('.user-name').first(),
				4.5,
				'mobile nav user name'
			);
			await expectTextContrast(
				mobileMenu.locator('.user-email').first(),
				4.5,
				'mobile nav user email'
			);
			await expectTextContrast(
				mobileMenu.locator('.logout-button').first(),
				4.5,
				'mobile nav logout button'
			);

			await captureEvidence(page, `${theme}-mobile-navigation.png`);
		});
	}
});

test.describe('Login surface contrast', () => {
	for (const theme of THEMES) {
		test(`${theme} login form meets contrast thresholds`, async ({ page }) => {
			await seedTheme(page, theme);
			await page.goto('/login');
			await waitForHydration(page);
			await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
			await settleThemeTransition(page);

			await expectTextContrast(page.locator('.brand-text .title'), 4.5, 'login title');
			await expectTextContrast(page.locator('.gateway-title'), 4.5, 'login eyebrow');
			await expectTextContrast(page.locator('.input-group label').first(), 4.5, 'login label');
			await expectTextContrast(page.locator('#username'), 4.5, 'login input');
			await expectBorderContrast(page.locator('#username'), 'top', 3, 'login input boundary');
			await expectTextContrast(page.locator('.btn-login'), 4.5, 'login button');
			await expectTextContrast(page.locator('.login-footer p'), 4.5, 'login footer');
		});
	}
});

test.describe('Axe color-contrast scans on representative pages in both themes', () => {
	for (const theme of THEMES) {
		test(`${theme} dashboard has no serious/critical color-contrast violations`, async ({ page }) => {
			await loginAsAdmin(page);
			await mockInventoryPages(page);
			await seedTheme(page, theme);
			await page.goto('/');
			await waitForHydration(page);
			await expect(page.getByText('Fleet Overview').first()).toBeVisible();
			await expectNoColorContrastAxeViolations(page, `${theme} dashboard`);
		});

		test(`${theme} instances page has no serious/critical color-contrast violations`, async ({
			page
		}) => {
			await loginAsAdmin(page);
			await mockInventoryPages(page);
			await seedTheme(page, theme);
			await page.goto('/vms');
			await waitForHydration(page);
			await expect(page.getByRole('link', { name: 'web-server' }).first()).toBeVisible();
			await expectNoColorContrastAxeViolations(page, `${theme} instances`);
		});

		test(`${theme} login page has no serious/critical color-contrast violations`, async ({ page }) => {
			await seedTheme(page, theme);
			await page.goto('/login');
			await waitForHydration(page);
			await expect(page.getByRole('button', { name: /authenticate session/i })).toBeVisible();
			await expectNoColorContrastAxeViolations(page, `${theme} login`);
		});
	}
});
