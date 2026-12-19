import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

import QuickActions from './QuickActions.svelte';

function dispatchKey(target: Element, key: string): KeyboardEvent {
	const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
	target.dispatchEvent(event);
	return event;
}

describe('QuickActions.svelte', () => {
	afterEach(() => {
		cleanup();
		localStorage.clear();
		document.body.style.overflow = '';
	});

	it('does not intercept Enter or arrows on clear and option buttons', async () => {
		render(QuickActions, { props: { open: true } });
		const input = screen.getByRole('textbox', { name: 'Quick action search' });

		await fireEvent.input(input, { target: { value: 'vm' } });
		const clearButton = await waitFor(() =>
			screen.getByRole('button', { name: 'Clear search' })
		);
		expect(dispatchKey(clearButton, 'Enter').defaultPrevented).toBe(false);

		const options = await screen.findAllByRole('option');
		expect(options.length).toBeGreaterThan(1);
		expect(dispatchKey(options[0], 'Enter').defaultPrevented).toBe(false);
		expect(dispatchKey(options[0], 'ArrowDown').defaultPrevented).toBe(false);
		expect(options[0].getAttribute('aria-selected')).toBe('true');
		expect(screen.getByRole('dialog', { name: 'Quick actions' })).toBeTruthy();
	});
});
