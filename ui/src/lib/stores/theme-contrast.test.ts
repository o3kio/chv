// @vitest-environment node
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

/**
 * Measures the semantic theme tokens declared in `src/app.css` against the
 * WCAG 2.x contrast thresholds. This reads the real stylesheet, resolves the
 * `var(--token, fallback)` aliases per theme, and checks the pairs consumed by
 * the UI instead of duplicating a hand-maintained color table.
 */

const css = readFileSync(fileURLToPath(new URL('../../app.css', import.meta.url)), 'utf8');

function declarationsFor(selector: string): Record<string, string> {
	const match = css.match(new RegExp(`^${selector}\\s*\\{([\\s\\S]*?)^\\}`, 'm'));
	if (!match) throw new Error(`Missing CSS block for ${selector}`);
	const contents = match[1].replace(/\/\*[\s\S]*?\*\//g, '');
	const declarations: Record<string, string> = {};
	for (const entry of contents.split(';')) {
		const separator = entry.indexOf(':');
		if (separator === -1) continue;
		const name = entry.slice(0, separator).trim();
		const value = entry.slice(separator + 1).trim();
		if (name.startsWith('--')) declarations[name.slice(2)] = value;
	}
	return declarations;
}

const lightRaw = declarationsFor(':root');
const darkRaw = { ...lightRaw, ...declarationsFor('\\[data-theme="dark"\\]') };

function createResolver(raw: Record<string, string>) {
	const cache = new Map<string, string>();

	function resolve(name: string, stack: string[] = []): string {
		const cached = cache.get(name);
		if (cached !== undefined) return cached;
		if (stack.includes(name)) throw new Error(`Circular token reference: ${[...stack, name].join(' -> ')}`);
		const value = raw[name];
		if (value === undefined) throw new Error(`Missing CSS token: --${name}`);

		const resolved = value.replace(
			/var\(\s*--([a-zA-Z0-9-]+)\s*(?:,\s*([^)]+))?\)/g,
			(match, token: string, fallback?: string) => {
				if (raw[token] !== undefined) return resolve(token, [...stack, name]);
				return fallback?.trim() ?? match;
			}
		);
		cache.set(name, resolved);
		return resolved;
	}

	return resolve;
}

function parseRgb(color: string): [number, number, number] {
	const value = color.trim();
	const hex = value.match(/^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/);
	if (hex) {
		const digits =
			hex[1].length === 3
				? hex[1]
						.split('')
						.map((digit) => digit + digit)
						.join('')
				: hex[1];
		return [
			parseInt(digits.slice(0, 2), 16) / 255,
			parseInt(digits.slice(2, 4), 16) / 255,
			parseInt(digits.slice(4, 6), 16) / 255
		];
	}
	const rgb = value.match(/^rgba?\(([^)]+)\)$/);
	if (rgb) {
		const parts = rgb[1].split(',').map((part) => part.trim());
		return [Number(parts[0]) / 255, Number(parts[1]) / 255, Number(parts[2]) / 255];
	}
	throw new Error(`Unsupported CSS color: ${value}`);
}

function relativeLuminance(color: string): number {
	const channel = (value: number) =>
		value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
	const [r, g, b] = parseRgb(color).map(channel);
	return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(foreground: string, background: string): number {
	const [lighter, darker] = [
		relativeLuminance(foreground),
		relativeLuminance(background)
	].sort((a, b) => b - a);
	return (lighter + 0.05) / (darker + 0.05);
}

type Pair = [foreground: string, background: string, minimum: number];

const textPairs: Pair[] = [
	['content-text', 'content-bg', 4.5],
	['content-text', 'content-surface', 4.5],
	['content-text', 'content-surface-muted', 4.5],
	['content-text', 'content-hover', 4.5],
	['content-text', 'content-selected', 4.5],
	['content-muted', 'content-bg', 4.5],
	['content-muted', 'content-surface', 4.5],
	['content-muted', 'content-surface-muted', 4.5],
	['content-muted', 'content-hover', 4.5],
	['content-muted', 'content-selected', 4.5],
	['content-subtle', 'content-bg', 4.5],
	['content-subtle', 'content-surface', 4.5],
	['content-subtle', 'content-surface-muted', 4.5],
	['content-placeholder', 'content-surface', 4.5],
	['content-placeholder', 'content-surface-muted', 4.5],
	['content-disabled-text', 'content-disabled-bg', 4.5],
	['action-primary-text', 'action-primary-bg', 4.5],
	['action-primary-text', 'action-primary-bg-hover', 4.5],
	['action-primary-text', 'action-primary-bg-active', 4.5],
	['action-secondary-text', 'action-secondary-bg', 4.5],
	['action-secondary-text', 'action-secondary-bg-hover', 4.5],
	['action-ghost-text', 'content-surface', 4.5],
	['action-ghost-text', 'content-surface-muted', 4.5],
	['action-ghost-text-hover', 'action-ghost-bg-hover', 4.5],
	['action-danger-text', 'action-danger-bg', 4.5],
	['action-danger-text', 'action-danger-bg-hover', 4.5],
	['action-danger-text', 'action-danger-bg-active', 4.5],
	['action-success-text', 'action-success-bg', 4.5],
	['action-success-text', 'action-success-bg-hover', 4.5],
	['action-warning-text', 'action-warning-bg', 4.5],
	['action-warning-text', 'action-warning-bg-hover', 4.5],
	['chart-axis-text', 'content-surface', 4.5],
	['chart-axis-text', 'content-bg', 4.5],
	['chart-legend-text', 'content-surface', 4.5],
	['chart-tooltip-text', 'chart-tooltip-bg', 4.5],
	['sidebar-text', 'sidebar-bg', 4.5],
	['sidebar-text', 'sidebar-surface', 4.5],
	['sidebar-text', 'sidebar-hover', 4.5],
	['sidebar-text-muted', 'sidebar-bg', 4.5],
	['sidebar-text-muted', 'sidebar-surface', 4.5],
	['sidebar-text-muted', 'sidebar-hover', 4.5],
	['sidebar-text-strong', 'sidebar-bg', 4.5],
	['sidebar-text-strong', 'sidebar-surface', 4.5],
	['sidebar-text-strong', 'sidebar-hover', 4.5],
	['sidebar-selected-text', 'sidebar-selected-bg', 4.5],
	['sidebar-success-text', 'sidebar-bg', 4.5],
	['sidebar-warning-text', 'sidebar-bg', 4.5],
	['sidebar-danger-text', 'sidebar-bg', 4.5],
	['sidebar-danger-text', 'sidebar-hover', 4.5],
	['sidebar-info-text', 'sidebar-bg', 4.5],
	...['healthy', 'warning', 'degraded', 'failed', 'unknown'].flatMap(
		(tone): Pair[] => [
			[`status-${tone}-text`, `status-${tone}-bg`, 4.5],
			[`status-${tone}-text`, 'content-surface', 4.5]
		]
	)
];

const nonTextPairs: Pair[] = [
	['content-focus', 'content-surface', 3],
	['content-focus', 'content-bg', 3],
	['content-focus', 'content-surface-muted', 3],
	['content-control-border', 'content-surface', 3],
	['content-control-border', 'content-bg', 3],
	['content-control-border', 'content-surface-muted', 3],
	['content-control-border-hover', 'content-surface', 3],
	['action-secondary-border', 'action-secondary-bg', 3],
	['action-secondary-border-hover', 'action-secondary-bg-hover', 3],
	['chart-series-primary', 'content-surface', 3],
	['chart-series-secondary', 'content-surface', 3],
	['chart-series-success', 'content-surface', 3],
	['chart-series-warning', 'content-surface', 3],
	['chart-series-danger', 'content-surface', 3],
	['sidebar-selected-indicator', 'sidebar-selected-bg', 3],
	['sidebar-selected-bg', 'sidebar-bg', 3],
	['sidebar-focus', 'sidebar-bg', 3],
	['sidebar-focus', 'sidebar-surface', 3],
	['sidebar-control-border', 'sidebar-bg', 3],
	['sidebar-control-border', 'sidebar-surface', 3],
	['sidebar-control-border-hover', 'sidebar-surface', 3],
	['sidebar-status-online', 'sidebar-bg', 3],
	['sidebar-status-offline', 'sidebar-bg', 3],
	['sidebar-status-error', 'sidebar-bg', 3]
];

describe.each([
	['light', lightRaw],
	['dark', darkRaw]
] as const)('%s theme semantic token contrast', (_themeName, raw) => {
	const resolve = createResolver(raw);

	it('meets AA text contrast for content, action, status, chart and sidebar roles', () => {
		const failures: string[] = [];
		for (const [foreground, background, minimum] of textPairs) {
			const ratio = contrast(resolve(foreground), resolve(background));
			if (ratio < minimum) {
				failures.push(`${foreground} on ${background}: ${ratio.toFixed(2)} < ${minimum}`);
			}
		}
		expect(failures).toEqual([]);
	});

	it('meets 3:1 for focus, control boundaries, state indicators and chart marks', () => {
		const failures: string[] = [];
		for (const [foreground, background, minimum] of nonTextPairs) {
			const ratio = contrast(resolve(foreground), resolve(background));
			if (ratio < minimum) {
				failures.push(`${foreground} on ${background}: ${ratio.toFixed(2)} < ${minimum}`);
			}
		}
		expect(failures).toEqual([]);
	});

	it('keeps decorative separators distinct from required control boundaries', () => {
		expect(resolve('content-border')).not.toBe(resolve('content-control-border'));
		expect(resolve('chart-grid')).not.toBe(resolve('content-control-border'));
		expect(contrast(resolve('content-control-border'), resolve('content-surface'))).toBeGreaterThanOrEqual(3);
	});

	it('resolves sidebar roles independently of the inverted content neutral scale', () => {
		expect(resolve('color-sidebar-bg')).toBe(resolve('sidebar-bg'));
		expect(resolve('color-sidebar-text')).toBe(resolve('sidebar-text'));
		expect(resolve('color-sidebar-text-active')).toBe(resolve('sidebar-text-active'));
		for (const role of [
			'sidebar-bg',
			'sidebar-surface',
			'sidebar-hover',
			'sidebar-text',
			'sidebar-text-muted',
			'sidebar-selected-bg',
			'sidebar-selected-text'
		]) {
			expect(raw[role]).toBeDefined();
			expect(raw[role]).not.toContain('--chv-color-neutral');
		}
	});
});

describe('sidebar theme invariants', () => {
	it('stays a dark surface with light text in both themes', () => {
		for (const raw of [lightRaw, darkRaw]) {
			const resolve = createResolver(raw);
			expect(relativeLuminance(resolve('sidebar-bg'))).toBeLessThan(0.1);
			expect(relativeLuminance(resolve('sidebar-text'))).toBeGreaterThan(0.5);
			expect(relativeLuminance(resolve('sidebar-text-strong'))).toBeGreaterThan(0.8);
		}
	});

	it('uses a distinct selected background and indicator in both themes', () => {
		for (const raw of [lightRaw, darkRaw]) {
			const resolve = createResolver(raw);
			expect(resolve('sidebar-selected-bg')).not.toBe(resolve('sidebar-bg'));
			expect(resolve('sidebar-selected-indicator')).not.toBe(resolve('sidebar-selected-bg'));
			expect(resolve('sidebar-selected-text')).not.toBe(resolve('sidebar-text'));
		}
	});
});
