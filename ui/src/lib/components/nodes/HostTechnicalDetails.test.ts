import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import HostTechnicalDetails from './HostTechnicalDetails.svelte';
import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';

const summary: NodeDetailModel['summary'] = {
	node_id: 'node-1',
	name: 'hv-01',
	cluster: 'default',
	state: 'online',
	health: 'healthy',
	version: 'v1.0.0',
	cpu: '16',
	memory: '64 GB',
	storage: '1 TB',
	network: '10 Gbps',
	maintenance: false,
	scheduling: true,
	metadata_received_at_ms: null
};

function badgeTone(container: HTMLElement, label: string): string | null {
	return within(container).getByText(label, { exact: true }).getAttribute('data-tone');
}

describe('HostTechnicalDetails', () => {
	afterEach(() => cleanup());

	it('tones rejected recorded failures as failed via the shared task vocabulary', () => {
		render(HostTechnicalDetails, {
			props: {
				summary,
				tasks: [
					{
						task_id: 'task-rejected',
						status: 'Rejected',
						summary: 'Drain host',
						operation: 'DrainNode',
						started_unix_ms: 1,
						error_code: 'POLICY_REJECTED'
					}
				],
				nowMs: 1_000,
				receivedAtMs: null
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		expect(badgeTone(failures, 'Rejected')).toBe('failed');
	});


	it('uses canonical task labels and tones for recorded failure badges', () => {
		render(HostTechnicalDetails, {
			props: {
				summary,
				tasks: [
					{
						task_id: 'task-running-error',
						status: 'Running',
						summary: 'Drain host',
						operation: 'DrainNode',
						started_unix_ms: 1,
						error_code: 'DRAIN_RETRY'
					}
				],
				nowMs: 1_000,
				receivedAtMs: null
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		expect(within(failures).getByText('In progress', { exact: true })).toBeTruthy();
		expect(within(failures).getByRole('img', { name: 'Task status: In progress' })).toBeTruthy();
	});

	it('sanitizes recorded failure diagnostics while preserving complete non-sensitive prose', () => {
		render(HostTechnicalDetails, {
			props: {
				summary,
				tasks: [
					{
						task_id: 'task-failed',
						status: 'Failed',
						summary: 'Drain host',
						operation: 'DrainNode',
						started_unix_ms: 1,
						error_code: 'DRAIN_FAILED',
						error_message: [
							'Drain failed: instance checkout-api-047 did not stop in time.',
							'Retry maintenance after the guest shuts down.',
							'password=host-password-secret',
							'Authorization: Bearer host-bearer-secret',
							'session_token=host-session-secret',
							'PATH=/usr/local/sbin:/usr/bin',
							'failure context {"env":{"HOME":"/root/host-secret-home"}}'
						].join('\n')
					}
				],
				nowMs: 1_000,
				receivedAtMs: null
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		const text = failures.textContent ?? '';
		expect(text).toContain(
			'Drain failed: instance checkout-api-047 did not stop in time.'
		);
		expect(text).toContain('Retry maintenance after the guest shuts down.');
		for (const secret of [
			'host-password-secret',
			'host-bearer-secret',
			'host-session-secret',
			'/usr/local/sbin',
			'/root/host-secret-home'
		]) {
			expect(text).not.toContain(secret);
		}
	});
});
