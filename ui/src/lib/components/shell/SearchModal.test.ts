import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { describe, expect, it, afterEach, beforeEach } from 'vitest';
import SearchModal from './SearchModal.svelte';
import { closeSearch, setSearchQuery } from '#lib/stores/search.svelte.ts';

describe('SearchModal.svelte', () => {
	let trigger: HTMLButtonElement;

	beforeEach(() => {
		trigger = document.createElement('button');
		trigger.type = 'button';
		trigger.textContent = 'Open search';
		document.body.appendChild(trigger);
		trigger.focus();
	});

	afterEach(() => {
		cleanup();
		trigger.remove();
		closeSearch();
		setSearchQuery('');
		document.body.style.overflow = '';
	});

	it('renders correctly when open', () => {
		render(SearchModal, { props: { open: true } });
		// The search modal contains a search input
		const input = screen.getByPlaceholderText(/Search/i);
		expect(input).toBeTruthy();
	});

	it('does not render when closed', () => {
		render(SearchModal, { props: { open: false } });
		const input = screen.queryByPlaceholderText(/Search/i);
		expect(input).toBeNull();
	});

	it('owns focus, traps Tab, marks background inert, and restores focus on Escape', async () => {
		render(SearchModal, { props: { open: true } });

		const dialog = screen.getByRole('dialog', { name: 'Global search' });
		expect(dialog.getAttribute('aria-modal')).toBe('true');
		const input = screen.getByRole('textbox', { name: 'Search' });

		await waitFor(() => expect(document.activeElement).toBe(input));
		expect(trigger.hasAttribute('inert')).toBe(true);
		expect(trigger.getAttribute('aria-hidden')).toBe('true');
		expect(document.body.style.overflow).toBe('hidden');

		// Entering a query adds the clear button as a second focusable control.
		await fireEvent.input(input, { target: { value: 'web-server' } });
		const clearButton = await waitFor(() =>
			screen.getByRole('button', { name: 'Clear search' })
		);

		// Shift+Tab from the first control wraps to the last; Tab wraps back.
		await fireEvent.keyDown(window, { key: 'Tab', shiftKey: true });
		expect(document.activeElement).toBe(clearButton);
		await fireEvent.keyDown(window, { key: 'Tab' });
		expect(document.activeElement).toBe(input);
		expect(dialog.contains(document.activeElement)).toBe(true);

		await fireEvent.keyDown(window, { key: 'Escape' });
		await waitFor(() => {
			expect(screen.queryByRole('dialog', { name: 'Global search' })).toBeNull();
		});
		expect(document.activeElement).toBe(trigger);
		expect(trigger.hasAttribute('inert')).toBe(false);
		expect(trigger.hasAttribute('aria-hidden')).toBe(false);
		expect(document.body.style.overflow).toBe('');
	});
});
