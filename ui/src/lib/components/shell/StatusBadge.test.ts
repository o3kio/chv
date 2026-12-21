import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import StatusBadge from './StatusBadge.svelte';

describe('StatusBadge', () => {
	afterEach(() => cleanup());

	it('preserves an explicit null power value instead of using the display label as the value', () => {
		render(StatusBadge, {
			props: {
				label: 'Not observed',
				tone: 'unknown',
				domain: 'power',
				value: null,
				source: 'observed',
				domainLabelOverride: 'Not observed'
			}
		});

		const badge = screen.getByRole('img', { name: 'Power state: Not observed' });
		expect(badge.getAttribute('data-status-icon')).toBe('help');
		expect(badge.getAttribute('data-status-value')).toBe('');
		expect(badge.className).toContain('status-unknown');
		expect(badge.className).not.toContain('status-healthy');
	});

	it('derives the icon and tone from the supplied power value and source', () => {
		render(StatusBadge, {
			props: {
				label: 'Running (desired)',
				tone: 'unknown',
				domain: 'power',
				value: 'running',
				source: 'desired',
				domainLabelOverride: 'Running (desired)'
			}
		});

		const badge = screen.getByRole('img', { name: 'Power state: Running (desired)' });
		expect(badge.getAttribute('data-status-icon')).toBe('help');
		expect(badge.getAttribute('data-status-value')).toBe('running');
		expect(badge.className).toContain('status-unknown');
	});
});
