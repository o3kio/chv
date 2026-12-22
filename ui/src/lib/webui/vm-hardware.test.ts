import { describe, expect, it } from 'vitest';
import {
	RESIZE_DISABLED_REASON,
	buildResizeVmPayload,
	computeEditability,
	formatMemoryGibInput,
	parseCpuCount,
	parseMemoryBytes,
	parseMemoryGib,
	validateComputeInput
} from './vm-hardware.ts';

describe('vm-hardware helpers', () => {
	it('enables compute edit only when desired and observed are both Stopped or Created', () => {
		expect(
			computeEditability({ desired_power_state: 'Stopped', observed_power_state: 'Stopped' })
		).toEqual({ enabled: true, reason: null });
		expect(
			computeEditability({ desired_power_state: 'Created', observed_power_state: 'created' })
		).toEqual({ enabled: true, reason: null });
		expect(
			computeEditability({ desired_power_state: 'Stopped', observed_power_state: 'Running' })
		).toEqual({ enabled: false, reason: RESIZE_DISABLED_REASON });
		expect(
			computeEditability({ desired_power_state: 'Running', observed_power_state: 'Stopped' })
		).toEqual({ enabled: false, reason: RESIZE_DISABLED_REASON });
		expect(
			computeEditability({ desired_power_state: 'Stopped', observed_power_state: null })
		).toEqual({ enabled: false, reason: RESIZE_DISABLED_REASON });
		expect(computeEditability({})).toEqual({
			enabled: false,
			reason: RESIZE_DISABLED_REASON
		});
		expect(
			computeEditability({
				desired_power_state: 'Stopped',
				observed_power_state: 'Stopped',
				power_state_source: 'authority',
				power_state: 'Failed'
			})
		).toEqual({ enabled: false, reason: RESIZE_DISABLED_REASON });
	});

	it('uses the exact backend reason when edit is unavailable', () => {
		expect(RESIZE_DISABLED_REASON).toBe(
			'Live CPU/memory change is not supported; stop the instance first'
		);
	});

	it('parses and formats compute values without guessing', () => {
		expect(parseCpuCount('2')).toBe(2);
		expect(parseCpuCount(' 4 ')).toBe(4);
		expect(parseCpuCount('0')).toBeNull();
		expect(parseCpuCount('1.5')).toBeNull();
		expect(parseMemoryBytes('4.0 GiB')).toBe(4 * 1024 ** 3);
		expect(parseMemoryBytes('4 GB')).toBe(4 * 1024 ** 3);
		expect(parseMemoryBytes('')).toBeNull();
		expect(formatMemoryGibInput('4.0 GiB')).toBe('4');
		expect(formatMemoryGibInput('1.5 GiB')).toBe('1.5');
		expect(parseMemoryGib('8')).toBe(8 * 1024 ** 3);
		expect(parseMemoryGib('0')).toBeNull();
		expect(validateComputeInput('4', '8')).toEqual({
			ok: true,
			cpuCount: 4,
			memoryBytes: 8 * 1024 ** 3
		});
		expect(validateComputeInput('0', '8')).toMatchObject({ ok: false });
		expect(validateComputeInput('4', '0')).toMatchObject({ ok: false });
	});

	it('builds the exact resize payload including expected_generation', () => {
		const payload = buildResizeVmPayload('vm-1', 4, 8 * 1024 ** 3, 7);
		expect(payload).toEqual({
			vm_id: 'vm-1',
			cpu_count: 4,
			memory_bytes: 8 * 1024 ** 3,
			expected_generation: 7
		});
		expect(Object.keys(payload ?? {})).toEqual([
			'vm_id',
			'cpu_count',
			'memory_bytes',
			'expected_generation'
		]);
	});

	it('fails closed for invalid payload inputs', () => {
		expect(buildResizeVmPayload('', 4, 8 * 1024 ** 3, 7)).toBeNull();
		expect(buildResizeVmPayload('vm-1', 0, 8 * 1024 ** 3, 7)).toBeNull();
		expect(buildResizeVmPayload('vm-1', 4, 0, 7)).toBeNull();
		expect(buildResizeVmPayload('vm-1', 4, 8 * 1024 ** 3, undefined)).toBeNull();
		expect(buildResizeVmPayload('vm-1', 4, 8 * 1024 ** 3, -1)).toBeNull();
	});
});
