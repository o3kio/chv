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
});
