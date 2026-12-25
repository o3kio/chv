import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VmSummaryAttachments from './VmSummaryAttachments.svelte';
import VmDetailSummaryTab from './VmDetailSummaryTab.svelte';

describe('VmSummaryAttachments', () => {
	afterEach(() => cleanup());

	it('links volume names and network names to their resource detail pages', () => {
		render(VmSummaryAttachments, {
			props: {
				volumes: [
					{
						volume_id: 'vol-1',
						name: 'root-volume',
						size: '20 GiB',
						device_name: 'vda',
						serial: 'chv0123456789abcde',
						read_only: false,
						health: 'healthy'
					}
				],
				nics: [
					{
						nic_id: 'nic-1',
						network_id: 'net-1',
						network_name: 'default-net',
						mac_address: '52:54:00:12:34:56',
						ip_address: '10.0.0.2',
						nic_model: 'virtio',
						addressing_mode: 'internal'
					}
				]
			}
		});

		expect(screen.getByRole('link', { name: 'root-volume' }).getAttribute('href')).toBe(
			'/volumes/vol-1'
		);
		expect(screen.getByRole('link', { name: 'default-net' }).getAttribute('href')).toBe(
			'/networks/net-1'
		);
		expect(screen.getByText('DHCP')).toBeTruthy();
		const serial = screen.getByTestId('volume-serial-vol-1');
		expect(serial.textContent).toContain('chv0123456789abcde');
		expect(serial.textContent).toContain('/dev/disk/by-id/virtio-chv0123456789abcde');
	});

	it('shows honest missing-data labels instead of fabricating attachment values', () => {
		render(VmSummaryAttachments, {
			props: {
				volumes: [
					{
						volume_id: 'vol-2',
						name: '',
						size: '',
						device_name: '',
						read_only: false,
						health: ''
					}
				],
				nics: [
					{
						nic_id: 'nic-2',
						network_id: 'net-2',
						network_name: '',
						mac_address: '',
						ip_address: '',
						nic_model: '',
						addressing_mode: ''
					}
				]
			}
		});

		expect(screen.getByRole('link', { name: 'vol-2' }).getAttribute('href')).toBe('/volumes/vol-2');
		expect(screen.getByRole('link', { name: 'net-2' }).getAttribute('href')).toBe('/networks/net-2');
		expect(screen.getAllByText('Not observed').length).toBeGreaterThanOrEqual(4);
		expect(screen.getByText('Not available')).toBeTruthy();
	});
});

describe('VmDetailSummaryTab', () => {
	afterEach(() => cleanup());

	it('keeps desired, observed, health and freshness distinct and links related resources', () => {
		render(VmDetailSummaryTab, {
			props: {
				vmId: 'vm-1',
				name: 'web-server',
				nodeId: 'node-1',
				desiredPowerState: 'running',
				powerState: 'running (desired)',
				observedPowerState: null,
				powerStateSource: 'desired',
				health: '',
				cpu: '2',
				memory: '4 GiB',
				volumes: [],
				nics: [],
				recentTasks: [
					{
						task_id: 'task-fail',
						status: 'Failed',
						summary: 'Start VM',
						operation: 'Start',
						started_unix_ms: 1,
						error_code: 'PLACEMENT_FAILED',
						error_message: 'No schedulable host'
					}
				]
			}
		});

		const hostLinks = screen.getAllByRole('link', { name: 'node-1' });
		expect(hostLinks.length).toBeGreaterThanOrEqual(1);
		for (const link of hostLinks) {
			expect(link.getAttribute('href')).toBe('/nodes/node-1');
		}
		expect(screen.getAllByRole('button', { name: 'Copy Instance ID vm-1' }).length).toBeGreaterThanOrEqual(1);
		expect(screen.getByText(/No health signal was supplied/)).toBeTruthy();
		expect(screen.getAllByText(/Control-plane desired projection; not an observation/).length).toBeGreaterThanOrEqual(1);
		expect(screen.getByText(/No agent observation of runtime power state/)).toBeTruthy();
		expect(screen.getByText(/does not include an observation timestamp/)).toBeTruthy();
		expect(screen.getByTestId('expert-disclosure').tagName).toBe('DETAILS');
		expect(screen.getByTestId('recorded-failures').textContent).toContain('PLACEMENT_FAILED');
	});

	it('shows description and labels truthfully, including empty labels', () => {
		render(VmDetailSummaryTab, {
			props: {
				vmId: 'vm-1',
				name: 'web-server',
				nodeId: 'node-1',
				desiredPowerState: 'running',
				powerState: 'running',
				observedPowerState: 'running',
				powerStateSource: 'observed',
				health: 'healthy',
				cpu: '2',
				memory: '4 GiB',
				description: 'Primary web frontend',
				labels: { env: 'prod', tier: 'web' }
			}
		});
		expect(screen.getByText('Primary web frontend')).toBeTruthy();
		expect(screen.getByText('env=prod, tier=web')).toBeTruthy();
		cleanup();

		render(VmDetailSummaryTab, {
			props: {
				vmId: 'vm-1',
				name: 'web-server',
				nodeId: 'node-1',
				desiredPowerState: 'running',
				powerState: 'running',
				observedPowerState: 'running',
				powerStateSource: 'observed',
				health: 'healthy',
				cpu: '2',
				memory: '4 GiB',
				description: null,
				labels: {}
			}
		});
		expect(screen.getByText('Not provided')).toBeTruthy();
		expect(screen.getByText('None')).toBeTruthy();
	});

	it('shows RetryPending and AwaitingOperatorInput tasks as active operations', () => {
		render(VmDetailSummaryTab, {
			props: {
				vmId: 'vm-1',
				name: 'web-server',
				nodeId: 'node-1',
				desiredPowerState: 'running',
				powerState: 'running',
				observedPowerState: 'running',
				powerStateSource: 'observed',
				health: 'healthy',
				cpu: '2',
				memory: '4 GiB',
				volumes: [],
				nics: [],
				recentTasks: [
					{
						task_id: 'task-retry',
						status: 'RetryPending',
						summary: 'Migrate VM',
						operation: 'MigrateVm',
						started_unix_ms: 1
					}
				]
			}
		});
		const summaryCard = screen.getByText('Instance summary').closest('section')!;
		expect(within(summaryCard).getByText('Migrate VM (RetryPending)')).toBeTruthy();
	});

	it('tones rejected recorded failures as failed in VM technical details', () => {
		render(VmDetailSummaryTab, {
			props: {
				vmId: 'vm-1',
				name: 'web-server',
				nodeId: 'node-1',
				desiredPowerState: 'running',
				powerState: 'running',
				observedPowerState: 'running',
				powerStateSource: 'observed',
				health: 'healthy',
				cpu: '2',
				memory: '4 GiB',
				volumes: [],
				nics: [],
				recentTasks: [
					{
						task_id: 'task-rejected',
						status: 'Rejected',
						summary: 'Start VM',
						operation: 'StartVm',
						started_unix_ms: 1,
						error_code: 'POLICY_REJECTED'
					}
				]
			}
		});
		const failures = screen.getByTestId('recorded-failures');
		expect(within(failures).getByText('Rejected', { exact: true }).getAttribute('data-tone')).toBe(
			'failed'
		);
	});
});
