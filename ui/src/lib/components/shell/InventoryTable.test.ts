import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import InventoryTable from './InventoryTable.svelte';

const columns = [
	{ key: 'name', label: 'Instance', sortable: true },
	{ key: 'node_id', label: 'Host', sortable: true },
	{ key: 'state', label: 'State' }
];

const rows = [
	{ name: 'vm-a', node_id: 'node-2', state: 'running' },
	{ name: 'vm-b', node_id: 'node-1', state: 'stopped' }
];

describe('InventoryTable sorting', () => {
	afterEach(() => cleanup());

	it('exposes aria-sort on sortable headers and keeps column header labels stable', () => {
		render(InventoryTable, {
			props: {
				columns,
				rows,
				sort: { field: 'name', direction: 'asc' },
				onSortChange: vi.fn()
			}
		});

		expect(screen.getByRole('columnheader', { name: 'Instance' }).getAttribute('aria-sort')).toBe(
			'ascending'
		);
		expect(screen.getByRole('columnheader', { name: 'Host' }).getAttribute('aria-sort')).toBe(
			'none'
		);
		expect(screen.getByRole('columnheader', { name: 'State' }).getAttribute('aria-sort')).toBeNull();
	});

	it('uses keyboard-operable header buttons to toggle and change sorting', async () => {
		const onSortChange = vi.fn();
		render(InventoryTable, {
			props: {
				columns,
				rows,
				sort: { field: 'name', direction: 'asc' },
				onSortChange
			}
		});

		const sortButton = screen.getByRole('button', { name: 'Instance' });
		expect(sortButton.tagName).toBe('BUTTON');
		await fireEvent.click(sortButton);
		expect(onSortChange).toHaveBeenLastCalledWith({ field: 'name', direction: 'desc' });

		await fireEvent.click(screen.getByRole('button', { name: 'Host' }));
		expect(onSortChange).toHaveBeenLastCalledWith({ field: 'node_id', direction: 'asc' });
	});

	it('renders static headers when no sort callback is provided', () => {
		render(InventoryTable, { props: { columns, rows } });
		expect(screen.queryByRole('button', { name: 'Instance' })).toBeNull();
		expect(screen.getByRole('columnheader', { name: 'Instance' }).getAttribute('aria-sort')).toBeNull();
	});
});
