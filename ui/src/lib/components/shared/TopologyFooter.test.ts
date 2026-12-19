import { render, screen, cleanup } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import TopologyFooter from './TopologyFooter.svelte';

describe('TopologyFooter', () => {
	afterEach(() => {
		cleanup();
	});

	it('surfaces the retained inventory refresh error without hiding the legend', () => {
		render(TopologyFooter, { props: { error: 'inventory unavailable' } });

		const alert = screen.getByRole('alert');
		expect(alert.textContent).toContain('Fleet inventory unavailable: inventory unavailable');
		expect(alert.textContent).toContain('Showing last known resources');
		expect(screen.getByText('Host')).toBeTruthy();
		expect(screen.getByText('Instance')).toBeTruthy();
	});
});
