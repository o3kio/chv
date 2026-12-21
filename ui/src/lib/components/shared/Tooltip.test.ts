import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import TooltipFixture from './TooltipFixture.svelte';

describe('Tooltip', () => {
	afterEach(cleanup);

	it('associates the description and opens on keyboard focus', async () => {
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		const descriptionId = trigger.getAttribute('aria-describedby');
		expect(descriptionId).toBeTruthy();
		expect(document.getElementById(descriptionId!)?.textContent).toBe('Observed Running state');
		await fireEvent.focusIn(trigger);
		expect(screen.getByRole('tooltip').classList.contains('tooltip-open')).toBe(true);
	});

	it('dismisses on Escape', async () => {
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		await fireEvent.focusIn(trigger);
		await fireEvent.keyDown(trigger, { key: 'Escape' });
		expect(screen.getByRole('tooltip').classList.contains('tooltip-open')).toBe(false);
	});
});
