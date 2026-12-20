import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import HostInstancesTable from './HostInstancesTable.svelte';

describe('HostInstancesTable', () => {
	afterEach(() => cleanup());

	it('renders real instance links and qualifies non-observed power projections', () => {
		render(HostInstancesTable, {
			props: {
				vms: [
					{
						vm_id: 'vm-1',
						name: 'web-server',
						power_state: 'running',
						desired_power_state: 'running',
						observed_power_state: null,
						power_state_source: 'desired',
						health: '',
						cpu: '2',
						memory: '4 GiB'
					}
				]
			}
		});

		expect(screen.getByRole('link', { name: 'web-server' }).getAttribute('href')).toBe('/vms/vm-1');
		const row = screen.getByRole('row', { name: /web-server/ });
		expect(within(row).getByText('running (desired)')).toBeTruthy();
		expect(within(row).getByText('Not observed')).toBeTruthy();
	});
});
