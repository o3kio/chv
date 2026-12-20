import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import VmDetailTabContent from './VmDetailTabContent.svelte';
import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';

vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));

const STATUS_TASKS: VmDetailModel['recent_tasks'] = [
	{
		task_id: 'task-rejected',
		status: 'Rejected',
		summary: 'Rejected operation',
		operation: 'StartVm',
		started_unix_ms: 1,
		error_code: 'POLICY_REJECTED'
	},
	{
		task_id: 'task-retry',
		status: 'RetryPending',
		summary: 'Retry operation',
		operation: 'StartVm',
		started_unix_ms: 2
	},
	{
		task_id: 'task-awaiting',
		status: 'AwaitingOperatorInput',
		summary: 'Awaiting operation',
		operation: 'StartVm',
		started_unix_ms: 3
	},
	{
		task_id: 'task-succeeded',
		status: 'Succeeded',
		summary: 'Completed operation',
		operation: 'StartVm',
		started_unix_ms: 4
	}
];

function makeDetail(currentTab = 'tasks'): VmDetailModel {
	return {
		state: 'ready',
		currentTab,
		summary: {
			vm_id: 'vm-1',
			name: 'web-server',
			node_id: 'node-1',
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: 'running',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4 GiB',
			attached_volumes: [],
			attached_nics: []
		},
		sections: [{ id: 'summary', label: 'Summary' }],
		recent_tasks: STATUS_TASKS,
		configuration: []
	};
}

function props(detail: VmDetailModel) {
	return {
		detail,
		consoleLoading: false,
		liveConsoleUrl: undefined,
		liveConsoleToken: undefined,
		liveConsoleExpiresAt: undefined,
		VmConsoleComponent: null,
		getConsoleUrl: async () => ({ url: '', token: '' }),
		bootLog: '',
		bootLogLoading: false,
		snapshots: [],
		snapshotsLoading: false,
		snapshotsError: null,
		events: [],
		eventsLoading: false,
		eventsError: null,
		onEnroll: () => {}
	};
}

describe('VmDetailTabContent', () => {
	afterEach(() => cleanup());

	it('tones instance task timeline badges with the shared task vocabulary', () => {
		render(VmDetailTabContent, { props: props(makeDetail()) });

		const section = screen.getByText('Instance tasks').closest('section')!;
		expect(within(section).getByText('Rejected').getAttribute('data-tone')).toBe('failed');
		expect(within(section).getByText('RetryPending').getAttribute('data-tone')).toBe('warning');
		expect(
			within(section).getByText('AwaitingOperatorInput').getAttribute('data-tone')
		).toBe('warning');
		expect(within(section).getByText('Succeeded').getAttribute('data-tone')).toBe('healthy');
	});
});
