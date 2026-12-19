import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

import CommandPalette from './CommandPalette.svelte';
import { closeCommandPalette, openCommandPalette } from '#lib/stores/commandPalette.svelte.ts';

function dispatchKey(target: Element, key: string): KeyboardEvent {
	const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
	target.dispatchEvent(event);
	return event;
}

describe('CommandPalette.svelte', () => {
	beforeEach(() => {
		openCommandPalette();
	});

	afterEach(() => {
		cleanup();
		closeCommandPalette();
		document.body.style.overflow = '';
	});

	it('does not intercept Enter or arrows on command option buttons', async () => {
		render(CommandPalette);
		const options = await screen.findAllByRole('option');
		expect(options.length).toBeGreaterThan(1);

		expect(dispatchKey(options[0], 'Enter').defaultPrevented).toBe(false);
		expect(dispatchKey(options[0], 'ArrowDown').defaultPrevented).toBe(false);
		expect(options[0].getAttribute('aria-selected')).toBe('true');
		expect(screen.getByRole('dialog', { name: 'Command palette' })).toBeTruthy();
	});
});
