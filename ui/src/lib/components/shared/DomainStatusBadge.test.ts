import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import DomainStatusBadge from './DomainStatusBadge.svelte';

describe('DomainStatusBadge', () => {
	afterEach(() => cleanup());

	it('falls back to the resolved visual label when an override is blank', () => {
		render(DomainStatusBadge, {
			props: {
				domain: 'health',
				value: '',
				labelOverride: '   '
			}
		});

		const badge = screen.getByRole('img', { name: 'Health: Not observed' });
		expect(badge.getAttribute('data-status-icon')).toBe('help');
		expect(badge.className).toContain('status-unknown');
		expect(badge.textContent).toContain('Not observed');
	});
});
