import { cleanup, fireEvent, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import VmDetailSupportRail from './VmDetailSupportRail.svelte';

function props(overrides: Record<string, unknown> = {}) {
	return {
		nodeId: '',
		configProps: [
			{
				label: 'vCPUs',
				value: 'Not available',
				subtext: 'Configured vCPU allocation was not supplied.'
			},
			{
				label: 'Instance ID',
				value: 'Not available',
				subtext: 'Instance ID was not supplied.'
			}
		],
		open: false,
		onToggle: vi.fn(),
		...overrides
	};
}

describe('VmDetailSupportRail', () => {
	afterEach(() => cleanup());

	it('keeps its aria-controls target in the DOM and hidden when collapsed', async () => {
		const onToggle = vi.fn();
		const { rerender } = render(VmDetailSupportRail, {
			props: props({ onToggle })
		});

		const toggle = screen.getByRole('button', { name: 'Expand details' });
		expect(toggle.getAttribute('aria-controls')).toBe('vm-support-rail-content');
		expect(toggle.getAttribute('aria-expanded')).toBe('false');
		const region = document.getElementById('vm-support-rail-content');
		expect(region).toBeTruthy();
		expect(region?.hasAttribute('hidden')).toBe(true);

		await fireEvent.click(toggle);
		expect(onToggle).toHaveBeenCalledTimes(1);

		await rerender(props({ open: true }));
		const expandedToggle = screen.getByRole('button', { name: 'Minimize details' });
		expect(expandedToggle.getAttribute('aria-expanded')).toBe('true');
		expect(document.getElementById('vm-support-rail-content')?.hasAttribute('hidden')).toBe(false);
	});

	it('renders configuration subtext in the expanded Instance details card', async () => {
		const { rerender } = render(VmDetailSupportRail, {
			props: props({ open: false })
		});
		await rerender(props({ open: true }));

		const detailsHeading = screen.getByText('Instance details');
		const detailsSection = detailsHeading.closest('section')!;
		expect(within(detailsSection).getByText('Configured vCPU allocation was not supplied.')).toBeTruthy();
		expect(within(detailsSection).getByText('Instance ID was not supplied.')).toBeTruthy();
	});
});
