import { describe, expect, it } from 'vitest';

import type { VmDetailModel } from './vm-detail-model.ts';
import {
	actionPowerState,
	isVmStarting,
	normalizeTone,
	powerStatusValue,
	reportedPowerLabel,
	statusTone
} from './vm-detail-power.ts';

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
		expect(
			reportedPowerLabel(summary({ observed_power_state: 'Running' }))
		).toBe('Running');
		expect(reportedPowerLabel(summary())).toBe('Not observed');
		expect(
			reportedPowerLabel(summary({ power_state_source: 'observed', observed_power_state: 'Running' }))
		).toBe('Running');
		expect(reportedPowerLabel(summary({ power_state_source: 'desired' }))).toBe(
			'Running (desired)'
		);
		expect(reportedPowerLabel(summary({ power_state_source: 'authority' }))).toBe(
			'Running (authority)'
		);
		expect(reportedPowerLabel(summary({ power_state: '', power_state_source: 'desired' }))).toBe(
			'Unknown'
		);
		expect(reportedPowerLabel(summary({ power_state: '', power_state_source: 'authority' }))).toBe(
			'Unknown'
		);
		expect(reportedPowerLabel(summary({ power_state_source: 'observed' }))).toBe('Not observed');
		expect(reportedPowerLabel(summary({ power_state: 'Stopped' }))).toBe('Not observed');
	});

	it('uses the observation rather than the desired-first projection when source is observed', () => {
		const desiredStoppedObservedRunning = summary({
			power_state: 'Stopped',
			observed_power_state: 'Running',
			power_state_source: 'observed'
		});
		expect(reportedPowerLabel(desiredStoppedObservedRunning)).toBe('Running');
		expect(statusTone(desiredStoppedObservedRunning)).toBe('healthy');
		expect(powerStatusValue(desiredStoppedObservedRunning)).toBe('Running');

		const desiredRunningObservedStopped = summary({
			power_state: 'Running',
			observed_power_state: 'Stopped',
			power_state_source: 'observed'
		});
		expect(reportedPowerLabel(desiredRunningObservedStopped)).toBe('Stopped');
		expect(statusTone(desiredRunningObservedStopped)).toBe('unknown');
		expect(powerStatusValue(desiredRunningObservedStopped)).toBe('Stopped');
	});

	it('never falls back to a projected power value when an observed reading is missing', () => {
		expect(
			powerStatusValue(summary({ power_state_source: 'observed', observed_power_state: null }))
		).toBeNull();
		expect(
			powerStatusValue(
				summary({ power_state_source: 'observed', observed_power_state: 'Stopped' })
			)
		).toBe('Stopped');
		expect(powerStatusValue(summary({ power_state_source: 'desired' }))).toBe('Running');
		expect(powerStatusValue(summary({ power_state_source: 'unknown' }))).toBeNull();
	});

	it('keeps authority, unknown and legacy-source presentation internally consistent', () => {
		const authorityRunning = summary({
			power_state: 'Running',
			observed_power_state: 'Stopped',
			power_state_source: 'authority'
		});
		expect(reportedPowerLabel(authorityRunning)).toBe('Running (authority)');
		expect(statusTone(authorityRunning)).toBe('unknown');
		expect(powerStatusValue(authorityRunning)).toBe('Running');

		const unknownSource = summary({
			power_state: 'Running',
			observed_power_state: 'Running',
			power_state_source: 'unknown'
		});
		expect(reportedPowerLabel(unknownSource)).toBe('Not observed');
		expect(statusTone(unknownSource)).toBe('unknown');
		expect(powerStatusValue(unknownSource)).toBeNull();

		const legacyObserved = summary({
			power_state: 'Stopped',
			observed_power_state: 'Running'
		});
		expect(reportedPowerLabel(legacyObserved)).toBe('Running');
		expect(statusTone(legacyObserved)).toBe('healthy');
		expect(powerStatusValue(legacyObserved)).toBe('Running');

		const legacyMissingObservation = summary({
			power_state: 'Running',
			desired_power_state: 'Running',
			observed_power_state: null
		});
		expect(reportedPowerLabel(legacyMissingObservation)).toBe('Not observed');
		expect(statusTone(legacyMissingObservation)).toBe('unknown');
		expect(powerStatusValue(legacyMissingObservation)).toBeNull();
	});

	it('never gives a desired projection a healthy or failed tone', () => {
		expect(statusTone(summary())).toBe('unknown');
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

	it('keeps action gating aligned with unknown and authority source precedence', () => {
		expect(
			actionPowerState(
				summary({
					power_state: 'Running',
					observed_power_state: 'Running',
					power_state_source: 'unknown'
				})
			)
		).toBe('Unknown');
		expect(
			actionPowerState(
				summary({
					power_state: 'Failed',
					observed_power_state: 'Running',
					power_state_source: 'authority'
				})
			)
		).toBe('Failed');
		expect(
			actionPowerState(
				summary({
					power_state: 'Stopped',
					observed_power_state: 'Running',
					power_state_source: 'authority'
				})
			)
		).toBe('Stopped');
	});

	it('treats desired-running without a matching observation as starting', () => {
		expect(
			isVmStarting(
				summary({
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: 'Stopped'
				})
			)
		).toBe(true);
		expect(
			isVmStarting(
				summary({
					power_state: 'Starting',
					desired_power_state: 'Running',
					observed_power_state: null
				})
			)
		).toBe(true);
		expect(
			isVmStarting(
				summary({
					power_state: 'Stopped',
					desired_power_state: 'Stopped',
					observed_power_state: 'Stopped'
				})
			)
		).toBe(false);
		expect(
			isVmStarting(
				summary({
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: 'Running'
				})
			)
		).toBe(false);
		expect(
			isVmStarting(
				summary({
					power_state: 'Paused',
					desired_power_state: 'Running',
					observed_power_state: 'Paused'
				})
			)
		).toBe(false);
	});
});
