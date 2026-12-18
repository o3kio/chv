import { afterEach, describe, expect, it } from 'vitest';
import {
	buildChartOptions,
	mergeChartOptions,
	resolveChartData,
	resolveCssValue,
	resolveCssVars
} from './chart-theme.ts';

describe('chart theme helpers', () => {
	afterEach(() => {
		for (const token of [
			'--chart-axis-text',
			'--chart-legend-text',
			'--chart-grid',
			'--chart-tooltip-bg',
			'--chart-tooltip-text',
			'--chart-tooltip-border',
			'--chart-series-primary',
			'--series-test'
		]) {
			document.documentElement.style.removeProperty(token);
		}
	});

	it('resolves CSS variable references and falls back for unknown tokens', () => {
		document.documentElement.style.setProperty('--series-test', '#123456');
		expect(resolveCssValue('var(--series-test)')).toBe('#123456');
		expect(resolveCssValue('var(--series-test, #000000)')).toBe('#123456');
		expect(resolveCssValue('var(--missing-token, #654321)')).toBe('#654321');
		expect(resolveCssValue('#abcdef')).toBe('#abcdef');
	});

	it('recursively resolves variables in nested chart data and options', () => {
		document.documentElement.style.setProperty('--series-test', '#123456');
		const resolved = resolveCssVars({
			labels: ['a'],
			datasets: [{ borderColor: 'var(--series-test)', backgroundColor: 'rgba(0, 0, 0, 0.1)' }],
			plugins: { labels: [{ value: 'var(--series-test)' }] }
		});
		expect(resolved.datasets[0].borderColor).toBe('#123456');
		expect(resolved.datasets[0].backgroundColor).toBe('rgba(0, 0, 0, 0.1)');
		expect(resolved.plugins.labels[0].value).toBe('#123456');
	});

	it('deep-merges chart options without mutating the caller values', () => {
		const base = {
			plugins: { legend: { display: true, labels: { color: '#local' } } },
			scales: { x: { ticks: { color: '#base' } } }
		};
		const merged = mergeChartOptions(base, {
			plugins: { legend: { display: false } },
			scales: { x: { ticks: { color: '#override' } } }
		});
		expect(merged.plugins.legend.display).toBe(false);
		expect(merged.plugins.legend.labels.color).toBe('#local');
		expect(merged.scales.x.ticks.color).toBe('#override');
		expect(base.plugins.legend.display).toBe(true);
	});

	it('builds options from the active theme tokens while honoring caller overrides', () => {
		document.documentElement.style.setProperty('--chart-axis-text', '#111111');
		document.documentElement.style.setProperty('--chart-legend-text', '#222222');
		document.documentElement.style.setProperty('--chart-grid', '#333333');
		document.documentElement.style.setProperty('--chart-tooltip-bg', '#444444');
		document.documentElement.style.setProperty('--chart-tooltip-text', '#555555');
		document.documentElement.style.setProperty('--chart-tooltip-border', '#666666');

		const options = buildChartOptions({
			plugins: { legend: { display: false } },
			scales: { y: { ticks: { color: 'var(--chart-axis-text)' } } }
		}) as Record<string, any>;

		expect(options.plugins.legend.display).toBe(false);
		expect(options.plugins.legend.labels.color).toBe('#222222');
		expect(options.plugins.tooltip.backgroundColor).toBe('#444444');
		expect(options.plugins.tooltip.titleColor).toBe('#555555');
		expect(options.plugins.tooltip.borderColor).toBe('#666666');
		expect(options.scales.x.ticks.color).toBe('#111111');
		expect(options.scales.y.ticks.color).toBe('#111111');
		expect(options.scales.y.grid.color).toBe('#333333');
	});

	it('resolves dataset CSS variables when preparing chart data', () => {
		document.documentElement.style.setProperty('--series-test', '#abcdef');
		const data = {
			labels: ['one'],
			datasets: [{ label: 'CPU', borderColor: 'var(--series-test)', data: [1] }]
		};
		const resolved = resolveChartData(data);
		expect(resolved.datasets[0].borderColor).toBe('#abcdef');
		expect(resolved.labels).toEqual(['one']);
	});
});
