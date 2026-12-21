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

	it('uses the observation label and tone when the desired-first projection differs', () => {
		render(HostInstancesTable, {
			props: {
				vms: [
					{
						vm_id: 'vm-observed-mismatch',
						name: 'observed-running',
						power_state: 'Stopped',
						desired_power_state: 'Stopped',
						observed_power_state: 'Running',
						power_state_source: 'observed',
						health: 'healthy',
						cpu: '2',
						memory: '4 GiB'
					}
				]
			}
		});

		const row = screen.getByRole('row', { name: /observed-running/ });
		const badge = within(row).getByRole('img', { name: 'Power state: Running' });
		expect(badge.getAttribute('data-status-icon')).toBe('play');
		expect(badge.getAttribute('data-status-value')).toBe('running');
		expect(badge.className).toContain('status-healthy');
		expect(badge.textContent).toContain('Running');
		expect(within(row).queryByText('Stopped')).toBeNull();
	});

	it('renders an explicit unknown source as Not observed regardless of the projection', () => {
		render(HostInstancesTable, {
			props: {
				vms: [
					{
						vm_id: 'vm-unknown-source',
						name: 'unknown-source',
						power_state: 'Running',
						desired_power_state: 'Running',
						observed_power_state: 'Running',
						power_state_source: 'unknown',
						health: 'unknown',
						cpu: '2',
						memory: '4 GiB'
					}
				]
			}
		});

		const row = screen.getByRole('row', { name: /unknown-source/ });
		const badge = within(row).getByRole('img', { name: 'Power state: Not observed' });
		expect(badge.getAttribute('data-status-icon')).toBe('help');
		expect(badge.className).toContain('status-unknown');
		expect(badge.getAttribute('data-status-value')).not.toBe('running');
		expect(within(row).queryByText('Running')).toBeNull();
	});

	it('renders an observed source with no observation as unknown rather than a healthy Play', () => {
		render(HostInstancesTable, {
			props: {
				vms: [
					{
						vm_id: 'vm-observed-missing',
						name: 'unobserved-server',
						power_state: 'running',
						desired_power_state: 'running',
						observed_power_state: null,
						power_state_source: 'observed',
						health: '',
						cpu: '2',
						memory: '4 GiB'
					}
				]
			}
		});

		const row = screen.getByRole('row', { name: /unobserved-server/ });
		const badge = within(row).getByRole('img', { name: 'Power state: Not observed' });
		expect(badge.getAttribute('data-status-icon')).toBe('help');
		expect(badge.className).toContain('status-unknown');
		expect(badge.className).not.toContain('status-healthy');
		expect(badge.textContent).toContain('Not observed');
		expect(within(row).queryByText('Running')).toBeNull();
	});
});
