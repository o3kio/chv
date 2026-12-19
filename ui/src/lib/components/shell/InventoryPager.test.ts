import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import InventoryPager from './InventoryPager.svelte';

describe('InventoryPager', () => {
	afterEach(() => cleanup());

	it('reports the result range and page summary and navigates safely', async () => {
		const onPageChange = vi.fn();
		render(InventoryPager, {
			props: {
				pagination: { page: 2, pageSize: 50, totalItems: 120, totalPages: 3 },
				onPageChange
			}
		});

		expect(screen.getByText('Showing 51–100 of 120')).toBeTruthy();
		expect(screen.getByTestId('pager-page-label').textContent).toBe('Page 2 of 3');
		const prev = screen.getByRole('button', { name: 'Previous page' }) as HTMLButtonElement;
		const next = screen.getByRole('button', { name: 'Next page' }) as HTMLButtonElement;
		expect(prev.disabled).toBe(false);
		expect(next.disabled).toBe(false);

		await fireEvent.click(prev);
		expect(onPageChange).toHaveBeenLastCalledWith(1);
		await fireEvent.click(next);
		expect(onPageChange).toHaveBeenLastCalledWith(3);
	});

	it('disables out-of-range navigation and avoids NaN in empty results', () => {
		render(InventoryPager, {
			props: {
				pagination: { page: 1, pageSize: 50, totalItems: 0, totalPages: 1 },
				onPageChange: vi.fn()
			}
		});

		expect(screen.getByText('0 results')).toBeTruthy();
		expect(screen.getByTestId('pager-page-label').textContent).toBe('Page 1 of 1');
		expect((screen.getByRole('button', { name: 'Previous page' }) as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByRole('button', { name: 'Next page' }) as HTMLButtonElement).disabled).toBe(true);
		expect(document.body.textContent).not.toMatch(/NaN|undefined/);
	});
});
