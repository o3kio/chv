import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import InventoryTable from './InventoryTable.svelte';

const columns = [
	{ key: 'name', label: 'Instance', sortable: true },
	{ key: 'state', label: 'State' }
];

const rows = [
	{ vm_id: 'vm-1', name: 'web', state: 'running' },
	{ vm_id: 'vm-2', name: 'db', state: 'stopped' }
];

describe('InventoryTable selection', () => {
	afterEach(() => cleanup());

	it('keeps selection strictly opt-in', () => {
		render(InventoryTable, { props: { columns, rows } });
		expect(screen.queryAllByRole('checkbox')).toHaveLength(0);
	});

	it('renders labelled row and header checkboxes and reports explicit ids', async () => {
		const onSelectionChange = vi.fn();
		const props = {
			columns,
			rows,
			selectable: true,
			selectedIds: [] as string[],
			rowId: (row: Record<string, unknown>) => String(row.vm_id),
			selectionRowLabel: (row: Record<string, unknown>) => `${row.name} (${row.vm_id})`,
			selectionLabel: 'instances on this page',
			onSelectionChange
		};
		const { rerender } = render(InventoryTable, { props });

		const header = screen.getByRole('checkbox', { name: 'Select all instances on this page' });
		const rowOne = screen.getByRole('checkbox', { name: 'Select web (vm-1)' });
		const rowTwo = screen.getByRole('checkbox', { name: 'Select db (vm-2)' });
		expect((header as HTMLInputElement).checked).toBe(false);
		expect((header as HTMLInputElement).indeterminate).toBe(false);

		await fireEvent.click(rowOne);
		expect(onSelectionChange).toHaveBeenLastCalledWith(['vm-1']);
		await rerender({ ...props, selectedIds: ['vm-1'] });
		expect((rowOne as HTMLInputElement).checked).toBe(true);

		await fireEvent.click(rowTwo);
		expect(onSelectionChange).toHaveBeenLastCalledWith(['vm-1', 'vm-2']);
		await rerender({ ...props, selectedIds: ['vm-1', 'vm-2'] });
		expect((rowTwo as HTMLInputElement).checked).toBe(true);
	});

	it('sets indeterminate state for a partial selection and toggles all rows', async () => {
		const onSelectionChange = vi.fn();
		render(InventoryTable, {
			props: {
				columns,
				rows,
				selectable: true,
				selectedIds: ['vm-1'],
				rowId: (row: Record<string, unknown>) => String(row.vm_id),
				selectionRowLabel: (row: Record<string, unknown>) => `${row.name} (${row.vm_id})`,
				onSelectionChange
			}
		});

		const header = screen.getByRole('checkbox', { name: /Select all/i }) as HTMLInputElement;
		await waitFor(() => expect(header.indeterminate).toBe(true));
		expect(header.checked).toBe(false);

		await fireEvent.change(header);
		expect(onSelectionChange).toHaveBeenLastCalledWith(['vm-1', 'vm-2']);
	});

	it('clears all rows when every row is selected and the header checkbox is clicked', async () => {
		const onSelectionChange = vi.fn();
		render(InventoryTable, {
			props: {
				columns,
				rows,
				selectable: true,
				selectedIds: ['vm-1', 'vm-2'],
				rowId: (row: Record<string, unknown>) => String(row.vm_id),
				onSelectionChange
			}
		});
		const header = screen.getByRole('checkbox', { name: /Select all/i }) as HTMLInputElement;
		expect(header.checked).toBe(true);
		await fireEvent.change(header);
		expect(onSelectionChange).toHaveBeenLastCalledWith([]);
	});
});
