import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import PopoverFixture from './PopoverFixture.svelte';

describe('Popover', () => {
	afterEach(cleanup);

	it('opens structured help and restores focus on Escape', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		expect(screen.getByRole('dialog', { name: 'Power state help' })).toBeTruthy();
		expect(screen.getByRole('link', { name: 'View tasks' })).toBeTruthy();
		await fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(trigger).toBe(document.activeElement);
	});
});
