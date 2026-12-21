import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import TooltipFixture from './TooltipFixture.svelte';
import TooltipActionFixture from './TooltipActionFixture.svelte';
import TooltipPinnedFixture from './TooltipPinnedFixture.svelte';

const viewportDescriptors = {
	innerWidth: Object.getOwnPropertyDescriptor(window, 'innerWidth'),
	innerHeight: Object.getOwnPropertyDescriptor(window, 'innerHeight')
};

function restoreViewport() {
	for (const key of ['innerWidth', 'innerHeight'] as const) {
		const descriptor = viewportDescriptors[key];
		if (descriptor) {
			Object.defineProperty(window, key, descriptor);
		} else {
			delete (window as unknown as Record<string, unknown>)[key];
		}
	}
}

describe('Tooltip', () => {
	afterEach(() => {
		cleanup();
		vi.useRealTimers();
		vi.restoreAllMocks();
		restoreViewport();
	});

	it('associates the description and opens on keyboard focus', async () => {
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		const descriptionId = trigger.getAttribute('aria-describedby');
		expect(descriptionId).toBeTruthy();
		expect(document.getElementById(descriptionId!)?.textContent).toBe('Observed Running state');
		await fireEvent.focusIn(trigger);
		expect(screen.getByRole('tooltip').classList.contains('tooltip-open')).toBe(true);
	});

	it('delays hover opening and keeps the tooltip briefly after pointer leave', async () => {
		vi.useFakeTimers();
		const { container } = render(TooltipFixture);
		const root = container.querySelector('.tooltip-root') as HTMLElement;
		const tooltip = screen.getByRole('tooltip');
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);

		await fireEvent.pointerEnter(root);
		await vi.advanceTimersByTimeAsync(249);
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);
		await vi.advanceTimersByTimeAsync(1);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.pointerLeave(root);
		await vi.advanceTimersByTimeAsync(79);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);
		await vi.advanceTimersByTimeAsync(1);
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);
	});

	it('clamps a tooltip inside the viewport near the right and bottom edges', async () => {
		Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1024 });
		Object.defineProperty(window, 'innerHeight', { configurable: true, value: 768 });
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			if (this.classList.contains('tooltip-root')) {
				return DOMRect.fromRect({ x: 1000, y: 10, width: 20, height: 20 });
			}
			if (this.getAttribute('role') === 'tooltip') {
				return DOMRect.fromRect({ x: 0, y: 0, width: 100, height: 50 });
			}
			return DOMRect.fromRect({ x: 0, y: 0, width: 0, height: 0 });
		});
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		await fireEvent.focusIn(trigger);
		const tooltip = screen.getByRole('tooltip');
		await vi.waitFor(() => expect(tooltip.style.left).toBe('916px'));
		expect(tooltip.style.top).toBe('38px');
	});


	it('pins on click or tap and survives pointer leave until outside click or focus loss', async () => {
		const { container } = render(TooltipFixture);
		const root = container.querySelector('.tooltip-root') as HTMLElement;
		const trigger = screen.getByRole('button', { name: 'Status' });
		const tooltip = screen.getByRole('tooltip');

		await fireEvent.click(trigger);
		await tick();
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.pointerLeave(root);
		await new Promise((resolve) => setTimeout(resolve, 120));
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.pointerDown(document.body);
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);

		await fireEvent.click(trigger);
		await tick();
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);
		await fireEvent.focusOut(root, { relatedTarget: document.body });
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);
	});

	it('does not hide an already-open tooltip when the pointer enters or re-enters', async () => {
		vi.useFakeTimers();
		const { container } = render(TooltipFixture);
		const root = container.querySelector('.tooltip-root') as HTMLElement;
		const trigger = screen.getByRole('button', { name: 'Status' });
		const tooltip = screen.getByRole('tooltip');

		await fireEvent.focusIn(trigger);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);
		await fireEvent.pointerEnter(root);
		await vi.advanceTimersByTimeAsync(300);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.pointerLeave(root);
		await vi.advanceTimersByTimeAsync(40);
		await fireEvent.pointerEnter(root);
		await vi.advanceTimersByTimeAsync(100);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);
	});

	it('clamps the fallback placement inside the viewport when neither side fits', async () => {
		Object.defineProperty(window, 'innerWidth', { configurable: true, value: 320 });
		Object.defineProperty(window, 'innerHeight', { configurable: true, value: 280 });
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			if (this.classList.contains('tooltip-root')) {
				return DOMRect.fromRect({ x: 100, y: 100, width: 20, height: 20 });
			}
			if (this.getAttribute('role') === 'tooltip') {
				return DOMRect.fromRect({ x: 0, y: 0, width: 100, height: 160 });
			}
			return DOMRect.fromRect({ x: 0, y: 0, width: 0, height: 0 });
		});
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		await fireEvent.focusIn(trigger);
		const tooltip = screen.getByRole('tooltip');
		await vi.waitFor(() => expect(tooltip.style.top).toBe('112px'));
		expect(tooltip.style.left).toBe('60px');
	});

	it('closes a pinned tooltip on Escape even when focus is outside the trigger', async () => {
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		const tooltip = screen.getByRole('tooltip');
		await fireEvent.click(trigger);
		await tick();
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.keyDown(document.body, { key: 'Escape' });
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);
	});

	it('repositions while open on capture-phase scroll and resize', async () => {
		Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1000 });
		Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 });
		let triggerRect = DOMRect.fromRect({ x: 100, y: 100, width: 20, height: 20 });
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			if (this.classList.contains('tooltip-root')) return triggerRect;
			if (this.getAttribute('role') === 'tooltip') {
				return DOMRect.fromRect({ x: 0, y: 0, width: 100, height: 40 });
			}
			return DOMRect.fromRect({ x: 0, y: 0, width: 0, height: 0 });
		});
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		await fireEvent.focusIn(trigger);
		const tooltip = screen.getByRole('tooltip');
		await vi.waitFor(() => expect(tooltip.style.left).toBe('60px'));

		triggerRect = DOMRect.fromRect({ x: 400, y: 200, width: 20, height: 20 });
		window.dispatchEvent(new Event('scroll'));
		await tick();
		expect(tooltip.style.left).toBe('360px');
		expect(tooltip.style.top).toBe('152px');

		triggerRect = DOMRect.fromRect({ x: 700, y: 500, width: 20, height: 20 });
		window.dispatchEvent(new Event('resize'));
		await tick();
		expect(tooltip.style.left).toBe('660px');
		expect(tooltip.style.top).toBe('452px');
	});

	it('clears pending timers when unmounted', async () => {
		vi.useFakeTimers();
		const { container, unmount } = render(TooltipFixture);
		const root = container.querySelector('.tooltip-root') as HTMLElement;
		await fireEvent.pointerEnter(root);
		expect(vi.getTimerCount()).toBeGreaterThan(0);
		unmount();
		expect(vi.getTimerCount()).toBe(0);
	});

	it('dismisses on Escape', async () => {
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		await fireEvent.focusIn(trigger);
		await fireEvent.keyDown(trigger, { key: 'Escape' });
		expect(screen.getByRole('tooltip').classList.contains('tooltip-open')).toBe(false);
	});

	it('consumes Escape before an enclosing focus trap listener while open', async () => {
		render(TooltipFixture);
		const trigger = screen.getByRole('button', { name: 'Status' });
		await fireEvent.focusIn(trigger);
		const parentEscape = vi.fn();
		window.addEventListener('keydown', parentEscape);
		try {
			await fireEvent.keyDown(trigger, { key: 'Escape' });
			expect(screen.getByRole('tooltip').classList.contains('tooltip-open')).toBe(false);
			expect(parentEscape).not.toHaveBeenCalled();

			await tick();
			await fireEvent.keyDown(document.body, { key: 'Escape' });
			expect(parentEscape).toHaveBeenCalledTimes(1);
		} finally {
			window.removeEventListener('keydown', parentEscape);
		}
	});

	it('dismisses all open tooltips on one Escape without reaching an enclosing focus trap', async () => {
		render(TooltipFixture);
		render(TooltipFixture);
		const triggers = screen.getAllByRole('button', { name: 'Status' });
		const tooltips = screen.getAllByRole('tooltip');
		await fireEvent.focusIn(triggers[0]);
		await fireEvent.focusIn(triggers[1]);
		expect(tooltips.every((tooltip) => tooltip.classList.contains('tooltip-open'))).toBe(true);

		const parentEscape = vi.fn();
		window.addEventListener('keydown', parentEscape);
		try {
			await fireEvent.keyDown(triggers[1], { key: 'Escape' });
			expect(tooltips.every((tooltip) => !tooltip.classList.contains('tooltip-open'))).toBe(true);
			expect(parentEscape).not.toHaveBeenCalled();

			await tick();
			await fireEvent.keyDown(document.body, { key: 'Escape' });
			expect(parentEscape).toHaveBeenCalledTimes(1);
		} finally {
			window.removeEventListener('keydown', parentEscape);
		}
	});

	it('closes an actionable child tooltip without pinning and still runs the child action', async () => {
		const onAction = vi.fn();
		render(TooltipActionFixture, { props: { onAction } });
		const save = screen.getByRole('button', { name: 'Save' });
		const tooltip = screen.getByRole('tooltip');

		await fireEvent.focusIn(save);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.click(save);
		expect(onAction).toHaveBeenCalledTimes(1);
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);

		// A second activation still runs the action and leaves no pinned overlay.
		await fireEvent.click(save);
		expect(onAction).toHaveBeenCalledTimes(2);
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);

		await fireEvent.pointerLeave(save.parentElement!);
		await new Promise((resolve) => setTimeout(resolve, 120));
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);
	});

	it('dismisses a pinned help tooltip on an adjacent control activation without blocking it', async () => {
		const onHelp = vi.fn();
		const onAdjacent = vi.fn();
		render(TooltipPinnedFixture, { props: { onHelp, onAdjacent } });
		const help = screen.getByRole('button', { name: 'Help' });
		const cancel = screen.getByRole('button', { name: 'Cancel' });
		const tooltip = screen.getByRole('tooltip');

		await fireEvent.click(help);
		expect(onHelp).toHaveBeenCalledTimes(1);
		expect(tooltip.classList.contains('tooltip-open')).toBe(true);

		await fireEvent.pointerDown(cancel);
		expect(tooltip.classList.contains('tooltip-open')).toBe(false);
		await fireEvent.click(cancel);
		expect(onAdjacent).toHaveBeenCalledTimes(1);
	});
});
