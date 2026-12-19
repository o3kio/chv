import { describe, expect, it } from 'vitest';
import { ariaSortFor, nextTableSort } from './useTableSorting';

describe('useTableSorting helpers', () => {
	it('starts a new column in its default direction and toggles existing columns', () => {
		expect(nextTableSort(null, 'cpu')).toEqual({ field: 'cpu', direction: 'asc' });
		expect(nextTableSort({ field: 'cpu', direction: 'asc' }, 'cpu')).toEqual({
			field: 'cpu',
			direction: 'desc'
		});
		expect(nextTableSort({ field: 'cpu', direction: 'desc' }, 'cpu')).toEqual({
			field: 'cpu',
			direction: 'asc'
		});
		expect(nextTableSort({ field: 'cpu', direction: 'desc' }, 'name')).toEqual({
			field: 'name',
			direction: 'asc'
		});
	});

	it('maps sort state to aria-sort values', () => {
		expect(ariaSortFor(null, 'name')).toBe('none');
		expect(ariaSortFor({ field: 'name', direction: 'asc' }, 'name')).toBe('ascending');
		expect(ariaSortFor({ field: 'name', direction: 'desc' }, 'name')).toBe('descending');
		expect(ariaSortFor({ field: 'name', direction: 'asc' }, 'cpu')).toBe('none');
	});
});
