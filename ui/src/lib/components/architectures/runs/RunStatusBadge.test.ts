import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import RunStatusBadge from './RunStatusBadge.svelte';

describe('RunStatusBadge', () => {
	afterEach(() => cleanup());

	it('exposes run progress as a live status region with its own accessible name', () => {
		render(RunStatusBadge, { props: { status: 'running' } });
		const status = screen.getByRole('status', { name: 'Run status: Running' });
		expect(status.getAttribute('data-status')).toBe('running');
		expect(status.textContent?.trim()).toBe('Running');
		// The visual domain mark is decorative inside the status region so
		// assistive technology does not announce a second conflicting name.
		expect(status.querySelector('[role="img"]')?.closest('[aria-hidden="true"]')).toBeTruthy();
	});

	it('honors a caller-supplied accessible label', () => {
		render(RunStatusBadge, { props: { status: 'failed', ariaLabel: 'Apply run failed' } });
		expect(screen.getByRole('status', { name: 'Apply run failed' })).toBeTruthy();
	});
});
