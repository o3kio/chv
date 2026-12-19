import { describe, expect, it } from 'vitest';

import type { VmDetailModel } from './vm-detail-model.ts';
import { actionPowerState, normalizeTone, reportedPowerLabel, statusTone } from './vm-detail-power.ts';

function summary(overrides: Partial<VmDetailModel['summary']> = {}): VmDetailModel['summary'] {
	return {
		vm_id: 'vm-1',
		name: 'vm-one',
		node_id: 'node-1',
		power_state: 'Running',
		health: 'healthy',
		cpu: '1',
		memory: '1 GiB',
		...overrides
	};
}

describe('vm-detail-power', () => {
	it('normalizes the existing power-state vocabulary', () => {
		expect(normalizeTone('Running')).toBe('healthy');
		expect(normalizeTone('Rebooting')).toBe('warning');
		expect(normalizeTone('Failed')).toBe('failed');
		expect(normalizeTone('something-new')).toBe('unknown');
	});

	it('qualifies projected power labels without relabeling observations', () => {
		expect(reportedPowerLabel(summary())).toBe('Running');
		expect(
			reportedPowerLabel(summary({ power_state_source: 'observed', observed_power_state: 'Running' }))
		).toBe('Running');
		expect(reportedPowerLabel(summary({ power_state_source: 'desired' }))).toBe(
			'Running (desired)'
		);
		expect(reportedPowerLabel(summary({ power_state_source: 'authority' }))).toBe(
			'Running (authority)'
		);
		expect(reportedPowerLabel(summary({ power_state: '' }))).toBe('Unknown');
		expect(reportedPowerLabel(summary({ power_state_source: 'observed' }))).toBe('Not observed');
	});

	it('never gives a desired projection a healthy or failed tone', () => {
		expect(statusTone(summary({ power_state_source: 'desired' }))).toBe('unknown');
		expect(
			statusTone(summary({ power_state: 'Failed', power_state_source: 'desired' }))
		).toBe('unknown');
		expect(statusTone(summary({ power_state_source: 'observed' }))).toBe('unknown');
		expect(
			statusTone(summary({ power_state_source: 'observed', observed_power_state: 'Running' }))
		).toBe('healthy');
		expect(statusTone(summary({ power_state: 'Failed', power_state_source: 'authority' }))).toBe(
			'failed'
		);
	});

	it('gates console and power actions on observation or authority only', () => {
		expect(
			actionPowerState(
				summary({
					power_state: 'Running',
					power_state_source: 'desired',
					observed_power_state: 'Stopped'
				})
			)
		).toBe('Stopped');
		expect(
			actionPowerState(
				summary({ power_state: 'Failed', power_state_source: 'authority' })
			)
		).toBe('Failed');
		expect(
			actionPowerState(
				summary({ power_state: 'Running', power_state_source: 'desired' })
			)
		).toBe('Unknown');
	});
});