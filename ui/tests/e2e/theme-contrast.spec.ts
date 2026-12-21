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
import { menuItemClasses } from '../../src/lib/components/shell/user-menu.ts';
import { highlightYAML } from '../../src/lib/components/shared/cloudinit-helpers.ts';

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

const mockNetworkDetail = {
	detail: {
		network_id: 'net-1',
		name: 'default-net',
		scope: 'global',
		health: 'healthy',
		exposure: 'private',
		policy: 'allow-all',
		cidr: '10.0.0.0/24',
		gateway: '10.0.0.1',
		dhcp_enabled: true,
		ipam_mode: 'internal',
		is_default: true,
		vlan_id: null,
		uplink_iface: null,
		uplink: null,
		l2_segment_id: null,
		mtu: 1500,
		dhcp_mode: null,
		migratable: false,
		untagged: false,
		role: 'tenant',
		attached_vms: [],
		created_at: '2026-12-11T00:00:00Z',
		last_task: '',
		alerts: 0,
		state: 'ready'
	}
};

const mockInstallStatus = {
	overall_state: 'degraded',
	data_root: '/var/lib/chv',
	database_path: '/var/lib/chv/chv.db',
	bridge: {
		name: 'chvbr0',
		exists: true,
		expected_ip: '10.0.0.1',
		actual_ip: '10.0.0.1',
		up: false
	},
	localdisk: { path: '/var/lib/chv/localdisk', ready: true },
	cloud_hypervisor: { path: '/usr/bin/cloud-hypervisor', found: true },
	cloudinit: { supported: true },
	checks: [],
	warnings: [],
	errors: []
};

const mockInstallWarningResult = {
	overall_state: 'degraded',
	actions_taken: [],
	warnings: ['Bridge link is down'],
	errors: []
};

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
			const oklch = value.match(
				/^oklch\(\s*([\d.]+)\s+([\d.]+)\s+(none|[\d.]+)(?:\s*\/\s*([\d.]+))?\s*\)$/i
			);
			if (oklch) {
				const lightness = Number(oklch[1]);
				const chroma = Number(oklch[2]);
				const hueToken = oklch[3].toLowerCase();
				const hue = ((hueToken === 'none' ? 0 : Number(hueToken)) * Math.PI) / 180;
				const alpha = Number(oklch[4] ?? 1);
				const a = chroma * Math.cos(hue);
				const b = chroma * Math.sin(hue);
				const lRoot = lightness + 0.3963377774 * a + 0.2158037573 * b;
				const mRoot = lightness - 0.1055613458 * a - 0.0638541728 * b;
				const sRoot = lightness - 0.0894841775 * a - 1.291485548 * b;
				const l = lRoot * lRoot * lRoot;
				const m = mRoot * mRoot * mRoot;
				const s = sRoot * sRoot * sRoot;
				const toSrgb = (channel: number) => {
					const linear = Math.max(0, Math.min(1, channel));
					return (linear <= 0.0031308 ? linear * 12.92 : 1.055 * Math.pow(linear, 1 / 2.4) - 0.055) * 255;
				};
				return [
					toSrgb(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
					toSrgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
					toSrgb(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
					alpha
				];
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

async function resolveCssColor(page: Page, variable: string): Promise<string> {
	return page.evaluate((name) => {
		const probe = document.createElement('span');
		probe.style.color = `var(${name})`;
		probe.style.position = 'absolute';
		probe.style.visibility = 'hidden';
		document.body.appendChild(probe);
		const value = getComputedStyle(probe).color;
		probe.remove();
		return value;
	}, variable);
}

async function expectDisabledControlContrast(page: Page, locator: Locator, label: string) {
	await expect(locator, `${label} should be visible`).toBeVisible();
	await expect(locator, `${label} should be disabled`).toBeDisabled();
	const reading = await measureContrast(locator);
	const expectedBackground = await resolveCssColor(page, '--content-disabled-bg');
	const expectedForeground = await resolveCssColor(page, '--content-disabled-text');
	expect(reading.background, `${label} background`).toBe(expectedBackground);
	expect(reading.foreground, `${label} foreground`).toBe(expectedForeground);
	expect(
		reading.ratio,
		`${label} (${reading.foreground} on ${reading.background})`
	).toBeGreaterThanOrEqual(4.5);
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
	// Wait for theme and control color transitions to settle before sampling
	// computed colors. Intermediate animation frames are not the steady UI state.
	await settleThemeTransition(page);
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
			nodes: violation.nodes.map((node) => ({
				target: node.target.join(' '),
				html: node.html,
				failureSummary: node.failureSummary
			}))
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
				page.locator('main#shell-main table tbody tr').first().locator('span.domain-status').first(),
				4.5,
				'power status'
			);

			await captureEvidence(page, `${theme}-desktop-navigation.png`);

			// Collapsed navigation opens the same sidebar on a dark drawer surface;
			// status icons must use sidebar-safe roles rather than content tokens.
			await page.getByRole('button', { name: 'Collapse navigation' }).click();
			await expect(page.locator('.collapsed-nav-trigger')).toBeVisible();
			await page.locator('.collapsed-nav-trigger').click();
			const collapsedDrawer = page.locator('#collapsed-navigation-drawer');
			await expect(collapsedDrawer).toBeVisible();
			await settleThemeTransition(page);
			await expectTextContrast(
				collapsedDrawer.locator('.sidebar-nav-link:not([aria-current="page"])').first(),
				4.5,
				'collapsed drawer nav link'
			);
			await expectTextContrast(
				collapsedDrawer.locator('.domain-status').first(),
				4.5,
				'collapsed drawer power status'
			);
			await page.getByRole('button', { name: 'Close navigation' }).click();
			await expect(collapsedDrawer).toHaveCount(0);
			await page.getByRole('button', { name: 'Expand navigation' }).click();
			await expect(page.locator('aside.shell-sidebar')).toBeVisible();

			// Mobile: open navigation drawer and measure the same sidebar roles.
			await page.setViewportSize({ width: 390, height: 844 });
			await page.goto('/');
			await waitForHydration(page);
			await page.getByRole('button', { name: 'Open menu' }).click();
			const mobileMenu = page.locator('#mobile-nav-menu');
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

test.describe('Disabled TextInput and Select rendered contrast', () => {
	for (const theme of THEMES) {
		test(`${theme} network edit disabled controls use disabled tokens`, async ({ page }) => {
			await loginAsAdmin(page);
			await mockInventoryPages(page);
			await mockApiResponse(page, '**/v1/networks/get', mockNetworkDetail);
			await seedTheme(page, theme);
			await page.goto('/networks/net-1');
			await waitForHydration(page);
			await expect(page.locator('h1', { hasText: 'default-net' })).toBeVisible();
			await page.getByRole('button', { name: 'Edit', exact: true }).click();

			const dialog = page.locator('[role="dialog"]');
			await expect(dialog.getByText('Edit network', { exact: true })).toBeVisible();
			await settleThemeTransition(page);

			const disabledInput = page.locator('#bridge-name');
			const disabledSelect = page.locator('#network-access-mode');
			const inputReading = await expectDisabledControlContrast(
				page,
				disabledInput,
				'disabled TextInput'
			);
			const selectReading = await expectDisabledControlContrast(
				page,
				disabledSelect,
				'disabled Select'
			);
			expect(selectReading.background).toBe(inputReading.background);
			expect(selectReading.foreground).toBe(inputReading.foreground);
		});
	}
});

test.describe('Install warning status contrast', () => {
	for (const theme of THEMES) {
		test(`${theme} install warning block uses semantic warning tokens`, async ({ page }) => {
			await loginAsAdmin(page);
			await setupCommonMocks(page);
			await mockApiResponse(page, '**/api/v1/install/status', mockInstallStatus);
			await mockApiResponse(page, '**/api/v1/install/bootstrap', mockInstallWarningResult);
			await seedTheme(page, theme);
			await page.goto('/install');
			await waitForHydration(page);
			await page.getByRole('button', { name: 'Bootstrap' }).click();

			const warningBlock = page.getByTestId('install-warning-block');
			await expect(warningBlock).toBeVisible();
			await settleThemeTransition(page);

			const labelReading = await expectTextContrast(
				warningBlock.getByText('Warnings:', { exact: true }),
				4.5,
				'install warning label'
			);
			const itemReading = await expectTextContrast(
				warningBlock.getByText('Bridge link is down'),
				4.5,
				'install warning item'
			);
			const expectedBackground = await resolveCssColor(page, '--status-warning-bg');
			const expectedForeground = await resolveCssColor(page, '--status-warning-text');
			expect(labelReading.background).toBe(expectedBackground);
			expect(labelReading.foreground).toBe(expectedForeground);
			expect(itemReading.background).toBe(expectedBackground);
			expect(itemReading.foreground).toBe(expectedForeground);
			if (theme === 'dark') {
				expect(labelReading.bgLuminance).toBeLessThan(0.1);
			}
		});
	}
});

test.describe('UserMenu state computed colors', () => {
	for (const theme of THEMES) {
		test(`${theme} UserMenu selected, focus, and danger items resolve to sidebar tokens`, async ({
			page
		}) => {
			await seedTheme(page, theme);
			await page.goto('/login');
			await waitForHydration(page);
			await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
			await settleThemeTransition(page);

			await page.evaluate(
				({ selected, selectedDanger, normal, danger }) => {
					const container = document.createElement('div');
					container.id = 'ux02-user-menu-fixture';
					container.className = 'bg-(--sidebar-bg) p-4';
					container.style.position = 'fixed';
					container.style.top = '0';
					container.style.left = '0';
					container.style.zIndex = '9999';

					const sentinel = document.createElement('button');
					sentinel.type = 'button';
					sentinel.id = 'ux02-user-menu-sentinel';
					sentinel.textContent = 'sentinel';
					container.appendChild(sentinel);

					for (const [state, classes, label] of [
						['selected', selected, 'Profile'],
						['danger-selected', selectedDanger, 'Sign out'],
						['default', normal, 'Theme'],
						['danger-default', danger, 'Sign out']
					] as const) {
						const button = document.createElement('button');
						button.type = 'button';
						button.dataset.state = state;
						button.className = classes;
						button.textContent = label;
						container.appendChild(button);
					}
					document.body.appendChild(container);
				},
				{
					selected: menuItemClasses(true),
					selectedDanger: menuItemClasses(true, true),
					normal: menuItemClasses(false),
					danger: menuItemClasses(false, true)
				}
			);

			const sidebarBg = await resolveCssColor(page, '--sidebar-bg');
			const sidebarText = await resolveCssColor(page, '--sidebar-text');
			const selectedBg = await resolveCssColor(page, '--sidebar-selected-bg');
			const selectedText = await resolveCssColor(page, '--sidebar-selected-text');
			const hoverBg = await resolveCssColor(page, '--sidebar-hover');
			const dangerText = await resolveCssColor(page, '--sidebar-danger-text');
			const strongText = await resolveCssColor(page, '--sidebar-text-strong');
			const fixture = page.locator('#ux02-user-menu-fixture');

			const selected = await expectTextContrast(
				fixture.locator('[data-state="selected"]'),
				4.5,
				'UserMenu selected item'
			);
			expect(selected.background).toBe(selectedBg);
			expect(selected.foreground).toBe(selectedText);

			const dangerSelected = await expectTextContrast(
				fixture.locator('[data-state="danger-selected"]'),
				4.5,
				'UserMenu selected danger item'
			);
			expect(dangerSelected.background).toBe(hoverBg);
			expect(dangerSelected.foreground).toBe(dangerText);

			const initialNormal = await expectTextContrast(
				fixture.locator('[data-state="default"]'),
				4.5,
				'UserMenu normal item'
			);
			expect(initialNormal.background).toBe(sidebarBg);
			expect(initialNormal.foreground).toBe(sidebarText);

			// Keyboard Tab into the selected item must preserve its selected color.
			await page.locator('#ux02-user-menu-sentinel').focus();
			await page.keyboard.press('Tab');
			await expect(fixture.locator('[data-state="selected"]')).toBeFocused();
			const focusedSelected = await measureContrast(
				fixture.locator('[data-state="selected"]')
			);
			expect(focusedSelected.background).toBe(selectedBg);
			expect(focusedSelected.foreground).toBe(selectedText);

			// Focus-visible on a normal item uses the strong sidebar text token.
			await page.locator('#ux02-user-menu-sentinel').focus();
			await page.keyboard.press('Tab');
			await page.keyboard.press('Tab');
			await page.keyboard.press('Tab');
			await expect(fixture.locator('[data-state="default"]')).toBeFocused();
			await settleThemeTransition(page);
			const focusedNormal = await expectTextContrast(
				fixture.locator('[data-state="default"]'),
				4.5,
				'UserMenu focused item'
			);
			expect(focusedNormal.background).toBe(hoverBg);
			expect(focusedNormal.foreground).toBe(strongText);

			await fixture.locator('[data-state="danger-default"]').hover();
			await expect
				.poll(async () => {
					const reading = await measureContrast(
						fixture.locator('[data-state="danger-default"]')
					);
					return `${reading.foreground}|${reading.background}`;
				})
				.toBe(`${dangerText}|${hoverBg}`);
		});
	}
});

test.describe('Cloud-init YAML preview computed contrast', () => {
	for (const theme of THEMES) {
		test(`${theme} preview token and comment colors use sidebar tokens`, async ({ page }) => {
			await seedTheme(page, theme);
			await page.goto('/login');
			await waitForHydration(page);
			await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
			await settleThemeTransition(page);

			const previewHtml = highlightYAML(
				"#cloud-config\nhostname: 'node-1'\nmtu: 1500\nuser: {{.User}}\n"
			);
			await page.evaluate((html) => {
				const preview = document.createElement('div');
				preview.id = 'ux02-yaml-preview';
				preview.className =
					'yaml-preview rounded-sm bg-(--sidebar-bg) text-(--sidebar-text) overflow-auto max-h-64';
				const pre = document.createElement('pre');
				pre.className = 'p-3 text-xs font-mono whitespace-pre-wrap';
				const code = document.createElement('code');
				code.innerHTML = html;
				pre.appendChild(code);
				preview.appendChild(pre);
				document.body.appendChild(preview);
			}, previewHtml);

			const preview = page.locator('#ux02-yaml-preview');
			const expectedBackground = await resolveCssColor(page, '--sidebar-bg');
			const tokens = [
				['comment', '.yaml-comment', '--sidebar-text-muted'],
				['key', '.yaml-key', '--sidebar-info-text'],
				['string', '.yaml-string', '--sidebar-success-text'],
				['number', '.yaml-number', '--sidebar-warning-text'],
				['variable', '.yaml-variable', '--sidebar-danger-text']
			] as const;

			for (const [label, selector, variable] of tokens) {
				const reading = await expectTextContrast(
					preview.locator(selector).first(),
					4.5,
					`Cloud-init preview ${label}`
				);
				expect(reading.background).toBe(expectedBackground);
				expect(reading.foreground).toBe(await resolveCssColor(page, variable));
			}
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
			await expect(page.getByRole('heading', { name: 'Overview', level: 1 })).toBeVisible();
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
