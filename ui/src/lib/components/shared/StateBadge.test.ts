import { render, screen, cleanup } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import StateBadge from './StateBadge.svelte';

describe('StateBadge', () => {
	afterEach(() => {
		cleanup();
	});

	it('renders applied architectures with the healthy tone', () => {
		const { container } = render(StateBadge, { props: { label: 'applied' } });
		expect(screen.getByText('applied')).toBeTruthy();
		expect(container.querySelector('.state-badge--healthy')).toBeTruthy();
		expect(container.querySelector('.state-badge--neutral')).toBeNull();
	});

	it('renders unknown status values with the neutral tone', () => {
		const { container } = render(StateBadge, { props: { label: 'mystery_state' } });
		expect(screen.getByText('mystery state')).toBeTruthy();
		expect(container.querySelector('.state-badge--neutral')).toBeTruthy();
	});
});
