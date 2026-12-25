import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VmTechnicalDetails from './VmTechnicalDetails.svelte';

const RAW_FAILURE = [
	'Placement rejected: no schedulable host has 8 GiB free memory. Desired running, observed stopped.',
	'Retry after freeing capacity or pinning a host.',
	'password=qual-password-secret-047',
	'Authorization: Bearer qual-bearer-secret-047',
	'CHV_SESSION_TOKEN=qual-session-secret-047',
	'PATH=/usr/local/sbin:/usr/local/bin:/usr/bin',
	'failure context {"env":{"PATH":"/opt/qual-secret-path","HOME":"/root/qual-home"}}'
].join('\n');

const EXPECTED_SECRETS = [
	'qual-password-secret-047',
	'qual-bearer-secret-047',
	'qual-session-secret-047',
	'/usr/local/sbin',
	'/opt/qual-secret-path',
	'/root/qual-home'
];

describe('VmTechnicalDetails recorded failures', () => {
	afterEach(() => cleanup());

	it('sanitizes credentials, session tokens, PATH and raw env dumps while preserving complete prose', () => {
		render(VmTechnicalDetails, {
			props: {
				vmId: 'vm-047',
				nodeId: 'node-2',
				recentTasks: [
					{
						task_id: 'task-failed-047',
						status: 'Failed',
						summary: 'Start instance checkout-api-047',
						operation: 'StartVM',
						started_unix_ms: 1,
						error_code: 'PLACEMENT_FAILED',
						error_message: RAW_FAILURE
					}
				]
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		const text = failures.textContent ?? '';
		expect(text).toContain(
			'Placement rejected: no schedulable host has 8 GiB free memory. Desired running, observed stopped.'
		);
		expect(text).toContain('Retry after freeing capacity or pinning a host.');
		expect(text).toContain('PLACEMENT_FAILED');
		for (const secret of EXPECTED_SECRETS) {
			expect(text).not.toContain(secret);
		}
	});

	it('uses canonical task vocabulary for recorded failure badges', () => {
		render(VmTechnicalDetails, {
			props: {
				vmId: 'vm-047',
				nodeId: 'node-2',
				recentTasks: [
					{
						task_id: 'task-running-error',
						status: 'Running',
						summary: 'Start instance checkout-api-047',
						operation: 'StartVM',
						started_unix_ms: 1,
						error_code: 'PLACEMENT_FAILED'
					}
				]
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		expect(within(failures).getByText('In progress', { exact: true })).toBeTruthy();
		expect(
			within(failures).getByRole('img', { name: 'Task status: In progress' })
		).toBeTruthy();
	});

	it('preserves arbitrary non-sensitive command-like diagnostics as selectable text', () => {
		const command = 'helper --verbose --host example.test failed: retry after freeing capacity';
		render(VmTechnicalDetails, {
			props: {
				vmId: 'vm-047',
				recentTasks: [
					{
						task_id: 'task-command',
						status: 'Failed',
						summary: 'Start instance checkout-api-047',
						operation: 'StartVM',
						started_unix_ms: 1,
						error_code: 'PLACEMENT_FAILED',
						error_message: command
					}
				]
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		expect(failures.textContent).toContain(command);
		expect(within(failures).getByText(command)).toBeTruthy();
	});

	it('renders HTML-like failure text as text without creating executable elements', () => {
		render(VmTechnicalDetails, {
			props: {
				vmId: 'vm-047',
				recentTasks: [
					{
						task_id: 'task-html',
						status: 'Failed',
						summary: 'Start instance checkout-api-047',
						operation: 'StartVM',
						started_unix_ms: 1,
						error_code: 'PLACEMENT_FAILED',
						error_message: 'Retry failed for <img src=x onerror="window.__xss=1"> command'
					}
				]
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		expect(failures.querySelector('img')).toBeNull();
		expect(failures.textContent).not.toContain('<img');
		expect(failures.textContent).toContain('PLACEMENT_FAILED');
		expect((window as unknown as { __xss?: number }).__xss).toBeUndefined();
	});
});

describe('VmTechnicalDetails guest platform UUID', () => {
	afterEach(() => cleanup());

	it('shows the read-only guest platform UUID as plain text', () => {
		render(VmTechnicalDetails, {
			props: {
				vmId: 'vm-047',
				platformUuid: '550e8400-e29b-41d4-a716-446655440000'
			}
		});

		const uuid = screen.getByText('550e8400-e29b-41d4-a716-446655440000');
		expect(uuid).toBeTruthy();
		expect(uuid.querySelector('input')).toBeNull();
	});

	it('reports a missing guest platform UUID honestly', () => {
		render(VmTechnicalDetails, { props: { vmId: 'vm-047' } });

		const label = screen.getByText('Guest platform UUID');
		expect(label.parentElement?.textContent).toContain('Not available');
	});
});

describe('VmTechnicalDetails volume serial', () => {
	afterEach(() => cleanup());

	it('shows the read-only disk serial and guest by-id path as plain text', () => {
		render(VmTechnicalDetails, {
			props: {
				vmId: 'vm-047',
				volumes: [
					{
						volume_id: 'vol-1',
						name: 'data',
						size: '20 GiB',
						device_name: 'vda',
						serial: 'chv0123456789abcde',
						read_only: false,
						health: 'healthy'
					}
				]
			}
		});

		const serial = screen.getByTestId('expert-volume-serial-vol-1');
		expect(serial.textContent).toContain('chv0123456789abcde');
		expect(serial.textContent).toContain('/dev/disk/by-id/virtio-chv0123456789abcde');
		expect(serial.querySelector('input')).toBeNull();
	});
});
