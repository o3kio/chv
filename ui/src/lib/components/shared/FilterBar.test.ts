import { render, screen, cleanup } from '@testing-library/svelte';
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
	}
];

describe('FilterBar.svelte', () => {
	afterEach(() => {
		cleanup();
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
});
