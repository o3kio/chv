export type SortDirection = 'asc' | 'desc';

export interface TableSortState {
	field: string;
	direction: SortDirection;
}

export interface UseTableSortingOptions {
	sort?: TableSortState | null;
	defaultDirection?: SortDirection;
	onSort?: (sort: TableSortState) => void;
}

export interface UseTableSortingResult {
	handleSort: (columnKey: string) => void;
	getSortDirection: (columnKey: string) => SortDirection | null;
	getAriaSort: (columnKey: string) => 'ascending' | 'descending' | 'none';
}

/**
 * Toggle a column's sort direction. Selecting the already-sorted column
 * flips asc/desc; selecting a new column starts in its default direction.
 */
export function nextTableSort(
	current: TableSortState | null | undefined,
	columnKey: string,
	defaultDirection: SortDirection = 'asc'
): TableSortState {
	if (current?.field === columnKey) {
		return {
			field: columnKey,
			direction: current.direction === 'asc' ? 'desc' : 'asc'
		};
	}
	return { field: columnKey, direction: defaultDirection };
}

export function ariaSortFor(
	sort: TableSortState | null | undefined,
	columnKey: string
): 'ascending' | 'descending' | 'none' {
	if (!sort || sort.field !== columnKey) return 'none';
	return sort.direction === 'asc' ? 'ascending' : 'descending';
}

export function useTableSorting(options: UseTableSortingOptions): UseTableSortingResult {
	function handleSort(columnKey: string) {
		if (!options.onSort) return;
		options.onSort(nextTableSort(options.sort, columnKey, options.defaultDirection));
	}

	function getSortDirection(columnKey: string): SortDirection | null {
		if (options.sort?.field !== columnKey) return null;
		return options.sort.direction;
	}

	function getAriaSort(columnKey: string): 'ascending' | 'descending' | 'none' {
		return ariaSortFor(options.sort, columnKey);
	}

	return {
		handleSort,
		getSortDirection,
		getAriaSort
	};
}
