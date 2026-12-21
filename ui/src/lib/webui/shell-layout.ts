export const DEFAULT_SIDEBAR_WIDTH = 248;
export const MIN_SIDEBAR_WIDTH = 200;
export const MAX_SIDEBAR_WIDTH = 360;

export function clampSidebarWidth(value: number): number {
	if (!Number.isFinite(value)) return DEFAULT_SIDEBAR_WIDTH;
	return Math.round(Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, value)));
}
