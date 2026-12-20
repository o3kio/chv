import { describe, expect, it } from 'vitest';
import {
	activeOperationFromTasks,
	formatBytes,
	formatInterfaceAddresses,
	healthPresentation,
	isActiveTaskStatus,
	maintenancePresentation,
	readOnlyPresentation,
	recordedFailures,
	resolveDetailTab,
	sourceExplanation,
	taskStatusTone
} from './detail-presentation.ts';
import { reportedPowerLabel, statusTone } from './vm-detail-power.ts';

describe('detail presentation helpers', () => {
	it('resolves tab state and falls back to summary for unknown or missing tabs', () => {
		const valid = ['summary', 'configuration', 'tasks'] as const;
		expect(resolveDetailTab('configuration', valid)).toBe('configuration');
		expect(resolveDetailTab('unknown', valid)).toBe('summary');
		expect(resolveDetailTab(null, valid)).toBe('summary');
		expect(resolveDetailTab('  tasks  ', valid)).toBe('tasks');
	});

	it('keeps missing health distinct and never treats an empty signal as healthy', () => {
		expect(healthPresentation('')).toMatchObject({
			value: 'Not observed',
			tone: 'unknown',
			rowTone: 'neutral'
		});
		expect(healthPresentation('healthy')).toMatchObject({
			value: 'healthy',
			tone: 'healthy',
			rowTone: 'healthy'
		});
		expect(healthPresentation('failed')).toMatchObject({
			value: 'failed',
			tone: 'failed',
			rowTone: 'failed'
		});
	});

	it('derives active operation from non-terminal tasks without inventing one', () => {
		expect(activeOperationFromTasks([])).toMatchObject({ value: 'None reported' });
		expect(
			activeOperationFromTasks([
				{ status: 'Succeeded', summary: 'Create VM' },
				{ status: 'Running', summary: 'Migrate VM' }
			]).value
		).toBe('Migrate VM (Running)');
	});

	it('includes every OperationStatus active status and UI aliases in active operations', () => {
		for (const status of [
			'Pending',
			'Accepted',
			'Running',
			'RetryPending',
			'AwaitingOperatorInput',
			'retry_pending',
			'retry-pending',
			'awaiting_operator_input',
			'awaiting-operator-input',
			'in_progress',
			'queued'
		]) {
			expect(isActiveTaskStatus(status), status).toBe(true);
		}
		for (const status of [
			'Succeeded',
			'Failed',
			'Rejected',
			'Cancelled',
			'Stale',
			'Conflict',
			''
		]) {
			expect(isActiveTaskStatus(status), status).toBe(false);
		}
		expect(
			activeOperationFromTasks([{ status: 'RetryPending', summary: 'Migrate VM' }]).value
		).toBe('Migrate VM (RetryPending)');
		expect(
			activeOperationFromTasks([{ status: 'AwaitingOperatorInput', summary: 'Resize VM' }]).value
		).toBe('Resize VM (AwaitingOperatorInput)');
	});

	it('tones retry-pending and awaiting-operator-input as active warnings', () => {
		expect(taskStatusTone('RetryPending')).toBe('warning');
		expect(taskStatusTone('retry-pending')).toBe('warning');
		expect(taskStatusTone('retry_pending')).toBe('warning');
		expect(taskStatusTone('AwaitingOperatorInput')).toBe('warning');
		expect(taskStatusTone('awaiting-operator-input')).toBe('warning');
		expect(taskStatusTone('awaiting_operator_input')).toBe('warning');
		expect(taskStatusTone('Succeeded')).toBe('healthy');
		expect(taskStatusTone('Failed')).toBe('failed');
	});

	it('preserves missing optional booleans instead of coercing them to false', () => {
		expect(maintenancePresentation(undefined)).toEqual({
			value: 'Not available',
			subtext: 'The host detail endpoint did not report a maintenance state.'
		});
		expect(maintenancePresentation(false)).toEqual({
			value: 'Off',
			subtext: 'Host maintenance state reported by the control plane.'
		});
		expect(maintenancePresentation(true)).toEqual({
			value: 'On',
			subtext: 'Host maintenance state reported by the control plane.'
		});
		expect(readOnlyPresentation(undefined)).toEqual({
			value: 'Not available',
			subtext: 'Read-only flag was not supplied by the control plane.'
		});
		expect(readOnlyPresentation(false)).toEqual({ value: 'No' });
		expect(readOnlyPresentation(true)).toEqual({ value: 'Yes' });
	});

	it('returns only recorded failure tasks', () => {
		const tasks = recordedFailures([
			{ task_id: 'ok', status: 'Succeeded' },
			{ task_id: 'status', status: 'Failed' },
			{ task_id: 'code', status: 'Succeeded', error_code: 'PLACEMENT_FAILED' },
			{ task_id: 'message', status: 'Succeeded', error_message: 'disk full' }
		]);
		expect(tasks.map((task) => task.task_id)).toEqual(['status', 'code', 'message']);
	});

	it('formats bytes and interface fields honestly when fields are absent', () => {
		expect(formatBytes(34359738368)).toBe('32 GiB');
		expect(formatBytes(null)).toBe('Not available');
		expect(formatInterfaceAddresses({})).toMatchObject({ value: 'Not observed' });
		expect(
			formatInterfaceAddresses({
				mac_address: '52:54:00:12:34:56',
				ip_address: '10.0.0.2',
				nic_model: 'virtio'
			}).value
		).toContain('MAC 52:54:00:12:34:56');
	});

	it('explains state sources and does not infer health from desired power', () => {
		expect(sourceExplanation('desired')).toContain('not an observation');
		const desiredSummary = {
			vm_id: 'vm-1',
			name: 'vm',
			node_id: 'node-1',
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: null,
			power_state_source: 'desired' as const,
			health: '',
			cpu: '2',
			memory: '4 GB'
		};
		expect(reportedPowerLabel(desiredSummary)).toBe('running (desired)');
		expect(statusTone(desiredSummary)).toBe('unknown');
	});
});
