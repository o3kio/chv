import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import FilterBar from './FilterBar.svelte';

const filters = [
	{ key: 'name', label: 'Name', type: 'text' as const },
	{
		key: 'state',
		label: 'State',
		type: 'select' as const,
		options: [
			{ value: 'running', label: 'Running' },
			{ value: 'stopped', label: 'Stopped' }
		]
	},
	{
		key: 'window',
		label: 'Window',
		type: 'select' as const,
		options: [
			{ value: '7d', label: 'Last 7 days' },
			{ value: 'all', label: 'All time' }
		],
		allIsActive: true,
		clearValue: 'all'
	}
];

describe('FilterBar.svelte', () => {
	afterEach(() => {
		cleanup();
	});

	it('keeps the main text search in the toolbar and advanced filters collapsed', async () => {
		render(FilterBar, {
			props: { filters, activeFilters: {}, onFilterChange: vi.fn(), onClearAll: vi.fn() }
		});
		expect(screen.getByLabelText('Name')).toBeTruthy();
		const panel = screen.getByTestId('filter-content');
		const toggle = screen.getByRole('button', { name: /Filters/ });
		expect(toggle.getAttribute('aria-expanded')).toBe('false');
		expect(panel.hasAttribute('hidden')).toBe(true);
		expect(panel.classList.contains('expanded')).toBe(false);
		await fireEvent.click(toggle);
		expect(toggle.getAttribute('aria-expanded')).toBe('true');
		expect(panel.hasAttribute('hidden')).toBe(false);
		expect(panel.classList.contains('expanded')).toBe(true);
	});

	it('generates unique control and input IDs per instance', () => {
		const props = {
			filters,
			activeFilters: {},
			onFilterChange: vi.fn(),
			onClearAll: vi.fn()
		};
		render(FilterBar, { props });
		render(FilterBar, { props });

		const toggles = screen.getAllByRole('button', { name: /Filters/ });
		expect(toggles).toHaveLength(2);
		const contentIds = toggles.map((toggle) => toggle.getAttribute('aria-controls'));
		expect(new Set(contentIds).size).toBe(2);
		expect(contentIds).not.toContain('filter-content');
		for (const id of contentIds) {
			expect(id).toBeTruthy();
			expect(document.getElementById(id!)).toBeTruthy();
		}

		const names = screen.getAllByLabelText('Name');
		expect(names).toHaveLength(2);
		const inputIds = names.map((input) => input.id);
		expect(new Set(inputIds).size).toBe(2);
		expect(inputIds).not.toContain('filter-name');
		for (const input of names) {
			expect(input.id).toBeTruthy();
			expect(document.getElementById(input.id)).toBeTruthy();
		}

		const allIds = Array.from(document.querySelectorAll('[id]')).map((el) => el.id);
		expect(new Set(allIds).size).toBe(allIds.length);
	});

	it('renders applied filter chips with filter context and accessible removal', async () => {
		const onFilterChange = vi.fn();
		render(FilterBar, {
			props: {
				filters,
			activeFilters: { name: 'web', state: 'running', window: 'all' },
				onFilterChange,
				onClearAll: vi.fn()
			}
		});

		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('web');
		expect(screen.queryByText('Name: web')).toBeNull();
		expect(screen.getByText('State: Running')).toBeTruthy();
		expect(screen.getByText('Window: All time')).toBeTruthy();
		expect(screen.getByRole('button', { name: /Filters/ }).textContent).toContain('2');
		const remove = screen.getByRole('button', { name: 'Remove State filter' });
		await fireEvent.click(remove);
		expect(onFilterChange).toHaveBeenCalledWith('state', '');
		const removeWindow = screen.getByRole('button', { name: 'Remove Window filter' });
		await fireEvent.click(removeWindow);
		expect(onFilterChange).toHaveBeenCalledWith('window', 'all');
	});

	it('still treats literal all as inactive unless the filter opts in', () => {
		render(FilterBar, {
			props: {
				filters,
				activeFilters: { state: 'all' },
				onFilterChange: vi.fn(),
				onClearAll: vi.fn()
			}
		});

		expect(screen.queryByText(/State:/)).toBeNull();
		expect(screen.queryByRole('button', { name: /Filters/ })?.textContent).not.toContain('1');
	});


	it('renders no chips or Clear all for a primary search alone', () => {
		render(FilterBar, {
			props: {
				filters,
				activeFilters: { name: 'web' },
				onFilterChange: vi.fn(),
				onClearAll: vi.fn()
			}
		});

		expect(screen.getByLabelText('Name')).toHaveProperty('value', 'web');
		expect(screen.queryByText('Name: web')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Clear all' })).toBeNull();
	});

	it('treats only true boolean values as active chips and filter counts', () => {
		const booleanFilters = [
			...filters,
			{ key: 'maintenance', label: 'Maintenance', type: 'boolean' as const }
		];
		render(FilterBar, {
			props: {
				filters: booleanFilters,
				activeFilters: { maintenance: 'false' },
				onFilterChange: vi.fn(),
				onClearAll: vi.fn()
			}
		});

		expect(screen.queryByText(/Maintenance:/)).toBeNull();
		expect(screen.queryByRole('button', { name: 'Clear all' })).toBeNull();
		expect(screen.getByRole('button', { name: /Filters/ }).textContent).not.toContain('1');

		cleanup();
		render(FilterBar, {
			props: {
				filters: booleanFilters,
				activeFilters: { maintenance: true },
				onFilterChange: vi.fn(),
				onClearAll: vi.fn()
			}
		});
		expect(screen.getByText('Maintenance: Yes')).toBeTruthy();
		expect(screen.getByRole('button', { name: /Filters/ }).textContent).toContain('1');
	});

	it('maps the generic All select option to the configured clear value', async () => {
		const onFilterChange = vi.fn();
		render(FilterBar, {
			props: {
				filters,
				activeFilters: { window: '7d' },
				onFilterChange,
				onClearAll: vi.fn()
			}
		});

		await fireEvent.click(screen.getByRole('button', { name: /Filters/ }));
		const select = screen.getByLabelText('Window') as HTMLSelectElement;
		await fireEvent.change(select, { target: { value: '' } });
		expect(onFilterChange).toHaveBeenCalledWith('window', 'all');
	});
});
