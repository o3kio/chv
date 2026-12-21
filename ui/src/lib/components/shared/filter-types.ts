export interface FilterOption {
	key: string;
	label: string;
	type: 'select' | 'text' | 'date' | 'boolean';
	options?: { value: string; label: string }[];
	placeholder?: string;
	allIsActive?: boolean;
	clearValue?: unknown;
}

export function booleanFilterValue(value: unknown): boolean {
	return value === true || value === 'true';
}

export function isFilterValueActive(filter: FilterOption | undefined, value: unknown): boolean {
	if (value === undefined || value === null || value === '') return false;
	if (filter?.type === 'boolean') return booleanFilterValue(value);
	if (value === 'all' && filter?.allIsActive !== true) return false;
	return true;
}
