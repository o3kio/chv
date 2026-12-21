import { describe, expect, it } from 'vitest';
import { clampSidebarWidth, DEFAULT_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH } from './shell-layout.ts';

describe('clampSidebarWidth', () => {
	it('keeps the navigation inside the supported range', () => {
		expect(clampSidebarWidth(120)).toBe(MIN_SIDEBAR_WIDTH);
		expect(clampSidebarWidth(500)).toBe(MAX_SIDEBAR_WIDTH);
		expect(clampSidebarWidth(247.6)).toBe(248);
	});

	it('uses the default for invalid stored values', () => {
		expect(clampSidebarWidth(Number.NaN)).toBe(DEFAULT_SIDEBAR_WIDTH);
		expect(clampSidebarWidth(Number.POSITIVE_INFINITY)).toBe(DEFAULT_SIDEBAR_WIDTH);
	});
});
