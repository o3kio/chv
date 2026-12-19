/**
 * Runtime chart theme resolution.
 *
 * Canvas cannot read CSS custom properties directly, so chart components
 * resolve the semantic `--chart-*` tokens from the active theme and rebuild
 * their Chart.js options/data whenever `data-theme` changes.
 */

export interface ChartTheme {
	axisText: string;
	legendText: string;
	grid: string;
	tooltipBg: string;
	tooltipText: string;
	tooltipBorder: string;
	seriesPrimary: string;
	seriesFill: string;
}

function readToken(name: string, fallback: string): string {
	if (typeof document === 'undefined' || typeof getComputedStyle !== 'function') {
		return fallback;
	}
	const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
	return value || fallback;
}

export function getChartTheme(): ChartTheme {
	return {
		axisText: readToken('--chart-axis-text', '#5f5c52'),
		legendText: readToken('--chart-legend-text', '#5f5c52'),
		grid: readToken('--chart-grid', '#dcd7cc'),
		tooltipBg: readToken('--chart-tooltip-bg', '#2d2926'),
		tooltipText: readToken('--chart-tooltip-text', '#fffaf3'),
		tooltipBorder: readToken('--chart-tooltip-border', '#4a433b'),
		seriesPrimary: readToken('--chart-series-primary', '#8f5a2a'),
		seriesFill: readToken('--chart-series-fill', 'rgba(143, 90, 42, 0.14)')
	};
}

const VAR_PATTERN = /var\(\s*(--[a-zA-Z0-9-]+)\s*(?:,\s*([^)]+))?\)/g;

export function resolveCssValue(value: string): string {
	if (!value.includes('var(') || typeof document === 'undefined') return value;
	return value.replace(VAR_PATTERN, (_match, token: string, fallback?: string) => {
		const resolved = getComputedStyle(document.documentElement).getPropertyValue(token).trim();
		return resolved || fallback?.trim() || value;
	});
}

export function resolveCssVars<T>(value: T): T {
	if (typeof value === 'string') return resolveCssValue(value) as T;
	if (Array.isArray(value)) return value.map((item) => resolveCssVars(item)) as T;
	if (value && typeof value === 'object') {
		const record = value as Record<string, unknown>;
		const output: Record<string, unknown> = {};
		for (const [key, entry] of Object.entries(record)) {
			output[key] = resolveCssVars(entry);
		}
		return output as T;
	}
	return value;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
	return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

export function mergeChartOptions<T extends Record<string, unknown>>(
	base: T,
	override: Record<string, unknown> | undefined
): T {
	if (!override) return { ...base };
	const merged: Record<string, unknown> = { ...base };
	for (const [key, value] of Object.entries(override)) {
		const current = merged[key];
		if (isPlainObject(current) && isPlainObject(value)) {
			merged[key] = mergeChartOptions(current, value);
		} else {
			merged[key] = value;
		}
	}
	return merged as T;
}

export function defaultChartOptions(): Record<string, unknown> {
	const theme = getChartTheme();
	return {
		responsive: true,
		maintainAspectRatio: false,
		plugins: {
			legend: {
				display: true,
				position: 'top',
				labels: {
					color: theme.legendText,
					usePointStyle: true,
					padding: 15,
					font: {
						size: 12,
						family: 'system-ui, -apple-system, sans-serif'
					}
				}
			},
			tooltip: {
				mode: 'index',
				intersect: false,
				backgroundColor: theme.tooltipBg,
				titleColor: theme.tooltipText,
				bodyColor: theme.tooltipText,
				footerColor: theme.tooltipText,
				borderColor: theme.tooltipBorder,
				borderWidth: 1,
				titleFont: {
					size: 13,
					family: 'system-ui, -apple-system, sans-serif'
				},
				bodyFont: {
					size: 12,
					family: 'system-ui, -apple-system, sans-serif'
				},
				padding: 12,
				cornerRadius: 8,
				displayColors: true
			}
		},
		scales: {
			x: {
				grid: { display: false },
				ticks: {
					font: {
						size: 11,
						family: 'system-ui, -apple-system, sans-serif'
					},
					color: theme.axisText
				}
			},
			y: {
				grid: {
					color: theme.grid,
					drawBorder: false
				},
				ticks: {
					font: {
						size: 11,
						family: 'system-ui, -apple-system, sans-serif'
					},
					color: theme.axisText
				}
			}
		},
		interaction: {
			mode: 'nearest',
			axis: 'x',
			intersect: false
		}
	};
}

export function buildChartOptions(override?: Record<string, unknown>): Record<string, unknown> {
	const theme = getChartTheme();
	const base = defaultChartOptions();
	// Theme-derived colors must win over stale hard-coded tokens while explicit
	// caller overrides (e.g. legend display, tick font) still merge in.
	const withTheme = mergeChartOptions(base, {
		plugins: {
			legend: { labels: { color: theme.legendText } },
			tooltip: {
				backgroundColor: theme.tooltipBg,
				titleColor: theme.tooltipText,
				bodyColor: theme.tooltipText,
				footerColor: theme.tooltipText,
				borderColor: theme.tooltipBorder
			}
		},
		scales: {
			x: { ticks: { color: theme.axisText } },
			y: { grid: { color: theme.grid }, ticks: { color: theme.axisText } }
		}
	});
	return resolveCssVars(mergeChartOptions(withTheme, override));
}

export function resolveChartData<T extends { datasets?: Record<string, unknown>[] }>(data: T): T {
	if (!data.datasets) return data;
	return {
		...data,
		datasets: data.datasets.map((dataset) => resolveCssVars(dataset))
	};
}
