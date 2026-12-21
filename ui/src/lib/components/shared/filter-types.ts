export interface FilterOption {
	key: string;
	label: string;
	type: 'select' | 'text' | 'date' | 'boolean';
	options?: { value: string; label: string }[];
	placeholder?: string;
	allIsActive?: boolean;
	clearValue?: unknown;
}
