import type { ListSort, PageMeta } from '#lib/bff/types.ts';

export type ListQueryUrl = {
	pathname: string;
	searchParams: { toString(): string; get(name: string): string | null };
};

export const DEFAULT_PAGE_SIZE = 50;
export const MAX_PAGE_SIZE = 200;

export type ListPageMeta = {
	page: number;
	pageSize: number;
	totalItems: number;
	totalPages: number;
};

export type SortDirection = 'asc' | 'desc';
export type SortAllowlist = Record<string, SortDirection>;

function safeNonNegativeInt(value: unknown): number | null {
	if (typeof value !== 'number' || !Number.isFinite(value)) return null;
	const truncated = Math.trunc(value);
	if (truncated < 0) return null;
	return truncated;
}

function safePositiveInt(value: unknown): number | null {
	const parsed = safeNonNegativeInt(value);
	if (parsed === null || parsed < 1) return null;
	return parsed;
}

/** Normalize a URL page parameter. Missing or malformed values become page 1. */
export function parsePageParam(raw: string | null | undefined): number {
	const trimmed = (raw ?? '').trim();
	if (!/^\d+$/.test(trimmed)) return 1;
	const parsed = Number(trimmed);
	if (!Number.isSafeInteger(parsed) || parsed < 1) return 1;
	return Math.min(parsed, 4_294_967_295);
}

export function parsePageSizeParam(raw: string | null | undefined): number {
	const trimmed = (raw ?? '').trim();
	if (!/^\d+$/.test(trimmed)) return DEFAULT_PAGE_SIZE;
	const parsed = Number(trimmed);
	if (!Number.isSafeInteger(parsed) || parsed < 1) return DEFAULT_PAGE_SIZE;
	return Math.min(parsed, MAX_PAGE_SIZE);
}

export function totalPagesFor(totalItems: number, pageSize: number): number {
	const safeTotal = Math.max(0, Math.trunc(Number.isFinite(totalItems) ? totalItems : 0));
	const safeSize = Math.max(1, Math.trunc(Number.isFinite(pageSize) ? pageSize : DEFAULT_PAGE_SIZE));
	if (safeTotal === 0) return 1;
	return Math.max(1, Math.ceil(safeTotal / safeSize));
}

/**
 * Normalize list response paging metadata into a safe model. Invalid values
 * fall back to the requested page/page size; empty datasets always resolve to
 * page 1 with one page so controls can never render `Page 0 of 0` or NaN.
 */
export function normalizePageMeta(
	raw: Partial<PageMeta> | null | undefined,
	requestedPage: number,
	requestedPageSize = DEFAULT_PAGE_SIZE
): ListPageMeta {
	const totalItems = safeNonNegativeInt(raw?.total_items) ?? 0;
	const pageSize =
		safePositiveInt(raw?.page_size) ??
		(Math.max(1, Math.trunc(Number.isFinite(requestedPageSize) ? requestedPageSize : DEFAULT_PAGE_SIZE)));
	const totalPages = totalPagesFor(totalItems, pageSize);
	// Prefer the validated requested page over echoed response metadata so a
	// stale/fallback mock or redirect cannot make the pager disagree with the
	// URL/page actually fetched. Out-of-range requests clamp to the last page.
	const requested = Math.max(1, Math.trunc(Number.isFinite(requestedPage) ? requestedPage : 1));
	const page = totalItems === 0 ? 1 : Math.min(requested, totalPages);
	return { page, pageSize, totalItems, totalPages };
}

export function emptyPageMeta(
	requestedPage: number,
	requestedPageSize = DEFAULT_PAGE_SIZE
): ListPageMeta {
	return normalizePageMeta(
		{ page: requestedPage, page_size: requestedPageSize, total_items: 0 },
		requestedPage,
		requestedPageSize
	);
}

export function normalizeAllowedToken(
	raw: string | null | undefined,
	allowed: readonly string[]
): string | undefined {
	const trimmed = (raw ?? '').trim();
	if (!trimmed || trimmed.toLowerCase() === 'all') return undefined;
	return allowed.find((candidate) => candidate.toLowerCase() === trimmed.toLowerCase());
}

export function normalizeLowerToken(
	raw: string | null | undefined,
	allowed: readonly string[],
	aliases: Record<string, string> = {}
): string | undefined {
	const trimmed = (raw ?? '').trim().toLowerCase();
	if (!trimmed || trimmed === 'all') return undefined;
	const mapped = aliases[trimmed] ?? trimmed;
	return allowed.find((candidate) => candidate === mapped);
}

export function parseDirection(raw: string | null | undefined): SortDirection | null {
	const normalized = (raw ?? '').trim().toLowerCase();
	if (normalized === 'asc' || normalized === 'ascending') return 'asc';
	if (normalized === 'desc' || normalized === 'descending') return 'desc';
	return null;
}

function splitSortValue(raw: string): { field: string; direction: string } {
	const [field = '', direction = ''] = raw.trim().split(/[:\s]+/, 2);
	return { field: field.trim(), direction: direction.trim() };
}

function findSortField(
	field: string,
	allowed: SortAllowlist
): { field: string; defaultDirection: SortDirection } | null {
	const wanted = field.trim().toLowerCase();
	if (!wanted) return null;
	for (const [candidate, defaultDirection] of Object.entries(allowed)) {
		if (candidate.toLowerCase() === wanted) {
			return { field: candidate, defaultDirection };
		}
	}
	return null;
}

/**
 * Parse URL sort state (`sort=field`, `dir=asc|desc`, or `sort=field:direction`)
 * against an allowlist, falling back to the endpoint default on malformed input.
 */
export function parseListSort(
	searchParams: URLSearchParams,
	allowed: SortAllowlist,
	fallback: ListSort
): ListSort {
	const rawSort = (searchParams.get('sort') ?? '').trim();
	if (!rawSort) return { ...fallback };
	const { field: rawField, direction: inlineDirection } = splitSortValue(rawSort);
	const match = findSortField(rawField, allowed);
	if (!match) return { ...fallback };
	const explicitDirection = parseDirection(inlineDirection);
	const urlDirection = parseDirection(searchParams.get('dir') ?? searchParams.get('sortDir'));
	const direction =
		explicitDirection ??
		urlDirection ??
		(match.field === fallback.field ? fallback.direction : match.defaultDirection);
	return { field: match.field, direction };
}

export function normalizeResponseSort(
	raw: ListSort | null | undefined,
	allowed: SortAllowlist,
	fallback: ListSort
): ListSort {
	if (!raw || typeof raw.field !== 'string') return { ...fallback };
	const match = findSortField(raw.field, allowed);
	const direction = parseDirection(raw.direction);
	if (!match || !direction) return { ...fallback };
	return { field: match.field, direction };
}

function hrefWithParams(pathname: string, params: URLSearchParams): string {
	const query = params.toString();
	return query ? `${pathname}?${query}` : pathname;
}

export interface FilterChangeOptions {
	preserveAll?: boolean;
	aliases?: readonly string[];
}

/** Update one filter and reset paging to page 1. */
export function filterChangeHref(
	current: ListQueryUrl,
	key: string,
	value: unknown,
	options: FilterChangeOptions = {}
): string {
	const params = new URLSearchParams(current.searchParams.toString());
	const keys = new Set([key, ...(options.aliases ?? [])]);
	const clear =
		value === undefined ||
		value === null ||
		value === '' ||
		(value === 'all' && !options.preserveAll) ||
		value === false;
	if (clear) {
		for (const candidate of keys) params.delete(candidate);
	} else {
		for (const candidate of keys) if (candidate !== key) params.delete(candidate);
		params.set(key, String(value));
	}
	params.delete('page');
	return hrefWithParams(current.pathname, params);
}

/**
 * Remove all active filters and reset paging while preserving sort/route
 * params. Optional explicit params let a page encode a clear-all default that
 * differs from an absent URL param (for example tasks' all-time window).
 */
export function clearFiltersHref(
	current: ListQueryUrl,
	filterKeys: readonly string[],
	explicit: Record<string, string> = {}
): string {
	const params = new URLSearchParams(current.searchParams.toString());
	for (const key of filterKeys) params.delete(key);
	for (const [key, value] of Object.entries(explicit)) params.set(key, value);
	params.delete('page');
	return hrefWithParams(current.pathname, params);
}

/** Persist an explicit sort and reset paging to page 1. */
export function sortChangeHref(current: ListQueryUrl, sort: ListSort): string {
	const params = new URLSearchParams(current.searchParams.toString());
	params.set('sort', sort.field);
	params.set('dir', sort.direction);
	params.delete('page');
	return hrefWithParams(current.pathname, params);
}

/** Persist the current page, omitting page=1 for a clean canonical URL. */
export function pageChangeHref(current: ListQueryUrl, page: number): string {
	const params = new URLSearchParams(current.searchParams.toString());
	const safePage = Number.isFinite(page) ? Math.max(1, Math.trunc(page)) : 1;
	if (safePage <= 1) params.delete('page');
	else params.set('page', String(safePage));
	return hrefWithParams(current.pathname, params);
}

/**
 * Return the canonical URL when the browser's page parameter does not match
 * the page actually rendered (for example after clamping an out-of-range
 * request to the last page). Returns null when no rewrite is needed.
 */
export function canonicalPageHref(current: ListQueryUrl, page: number): string | null {
	const safePage = Number.isFinite(page) ? Math.max(1, Math.trunc(page)) : 1;
	const expectedRaw = safePage <= 1 ? null : String(safePage);
	if (current.searchParams.get('page') === expectedRaw) return null;
	return pageChangeHref(current, safePage);
}

export function resultRangeLabel(meta: ListPageMeta): string {
	const { page, pageSize, totalItems, totalPages } = meta;
	if (totalItems <= 0) return '0 results';
	const safePage = Math.min(Math.max(1, page), totalPages);
	const start = Math.min(totalItems, (safePage - 1) * pageSize + 1);
	const end = Math.min(totalItems, safePage * pageSize);
	return `Showing ${start}–${end} of ${totalItems}`;
}

export function pageSummaryLabel(meta: ListPageMeta): string {
	return `Page ${meta.page} of ${meta.totalPages}`;
}
