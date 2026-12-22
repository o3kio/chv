import { describe, expect, it } from 'vitest';
import {
	MAX_MEMORY_BYTES,
	MEMORY_INPUT_BOUNDS,
	MEMORY_UNITS,
	NO_COMPUTE_CHANGE_ERROR,
	RESIZE_DISABLED_REASON,
	buildResizeVmPayload,
	computeEditability,
	memoryInputFromSummary,
	normalizeMemoryQuantity,
	parseCpuCount,
	parseMemoryBytes,
	parseMemoryInputBytes,
	parseMemoryQuantity,
	parseMemorySummary,
	validExpectedGeneration,
	validateComputeChange,
	type ComputeEditabilityInput,
	type MemoryUnit
} from './vm-hardware.ts';

const CURRENT = { cpu: '2', memory: '4.0 GiB' };

describe('vm-hardware editability', () => {
	it.each<[string, ComputeEditabilityInput, boolean]>([
		['stopped/stopped', { desired_power_state: 'Stopped', observed_power_state: 'Stopped' }, true],
		['created/created', { desired_power_state: 'Created', observed_power_state: 'created' }, true],
		[
			'stopped/running',
			{ desired_power_state: 'Stopped', observed_power_state: 'Running' },
			false
		],
		[
			'running/stopped',
			{ desired_power_state: 'Running', observed_power_state: 'Stopped' },
			false
		],
		[
			'paused/paused',
			{ desired_power_state: 'Paused', observed_power_state: 'Paused' },
			false
		],
		[
			'stopped/paused',
			{ desired_power_state: 'Stopped', observed_power_state: 'Paused' },
			false
		],
		[
			'pending/pending',
			{ desired_power_state: 'Pending', observed_power_state: 'Pending' },
			false
		],
		[
			'authority failed overrides quiescent states',
			{
				desired_power_state: 'Stopped',
				observed_power_state: 'Stopped',
				power_state_source: 'authority',
				power_state: 'Failed'
			},
			false
		],
		[
			'authority pending overrides quiescent states',
			{
				desired_power_state: 'Stopped',
				observed_power_state: 'Stopped',
				power_state_source: 'authority',
				power_state: 'Pending'
			},
			false
		],
		[
			'authority without a quiescent value fails closed',
			{
				desired_power_state: 'Stopped',
				observed_power_state: 'Stopped',
				power_state_source: 'authority',
				power_state: ''
			},
			false
		],
		[
			'unobserved',
			{ desired_power_state: 'Stopped', observed_power_state: null },
			false
		],
		[
			'missing desired',
			{ observed_power_state: 'Stopped' },
			false
		],
		['missing both', {}, false]
	])('handles %s', (_name, input, enabled) => {
		expect(computeEditability(input)).toEqual(
			enabled ? { enabled: true, reason: null } : { enabled: false, reason: RESIZE_DISABLED_REASON }
		);
	});

	it('uses the exact backend reason when edit is unavailable', () => {
		expect(RESIZE_DISABLED_REASON).toBe(
			'Live CPU/memory change is not supported; stop the instance first'
		);
	});
});

describe('vm-hardware memory parsing and bounds', () => {
	it.each<[string, number, string, MemoryUnit]>([
		['4.0 GiB', 4 * 1024 ** 3, '4', 'GiB'],
		['512.0 MiB', 512 * 1024 ** 2, '512', 'MiB'],
		['4.0 KiB', 4096, '4', 'KiB'],
		['100 B', 100, '100', 'B'],
		['1 B', 1, '1', 'B'],
		['1024.0 GiB', MAX_MEMORY_BYTES, '1024', 'GiB']
	])('parses and prefills %s exactly', (summary, bytes, quantity, unit) => {
		expect(parseMemorySummary(summary)).toEqual({ bytes, quantity, unit });
		expect(parseMemoryBytes(summary)).toBe(bytes);
		expect(memoryInputFromSummary(summary)).toEqual({ quantity, unit });
	});

	it('keeps small KiB/MiB/B values non-zero and never guesses unparseable summaries', () => {
		expect(memoryInputFromSummary('1.0 KiB')).toEqual({ quantity: '1', unit: 'KiB' });
		expect(memoryInputFromSummary('1.0 MiB')).toEqual({ quantity: '1', unit: 'MiB' });
		expect(memoryInputFromSummary('1 B')).toEqual({ quantity: '1', unit: 'B' });
		expect(memoryInputFromSummary('')).toEqual({ quantity: '', unit: 'GiB' });
		expect(memoryInputFromSummary('4 GB')).toEqual({ quantity: '', unit: 'GiB' });
		expect(memoryInputFromSummary('0 B')).toEqual({ quantity: '', unit: 'GiB' });
		expect(parseMemoryBytes('4 GB')).toBeNull();
		expect(parseMemoryBytes('0 B')).toBeNull();
		expect(parseMemoryBytes('1.5 B')).toBeNull();
		expect(parseMemoryBytes('1025.0 GiB')).toBeNull();
		expect(parseMemoryBytes('4.2 GiB')).toBeNull();
		expect(memoryInputFromSummary('4.2 GiB')).toEqual({ quantity: '4.2', unit: 'GiB' });
		expect(normalizeMemoryQuantity('4.0')).toBe('4');
		expect(normalizeMemoryQuantity('1.50')).toBe('1.5');
		expect(normalizeMemoryQuantity('100')).toBe('100');
	});

	it('aligns HTML bounds, client validation, and the BFF 1-byte..1-TiB range', () => {
		const above: Record<MemoryUnit, string> = {
			B: '1099511627777',
			KiB: '1073741825',
			MiB: '1048577',
			GiB: '1025'
		};
		for (const unit of MEMORY_UNITS) {
			const bounds = MEMORY_INPUT_BOUNDS[unit];
			expect(parseMemoryQuantity(bounds.min, unit)).toBe(1);
			expect(parseMemoryQuantity(bounds.max, unit)).toBe(MAX_MEMORY_BYTES);
			expect(parseMemoryQuantity(above[unit], unit)).toBeNull();
			expect(parseMemoryQuantity('0', unit)).toBeNull();
		}
		expect(parseMemoryQuantity('0.0009765625', 'KiB')).toBe(1);
		expect(parseMemoryQuantity('0.00048828125', 'KiB')).toBeNull();
		expect(parseMemoryQuantity('0.5', 'B')).toBeNull();
		expect(parseMemoryQuantity('1.0000000001', 'GiB')).toBeNull();
	});

	it('rounds operator-entered decimal quantities to the nearest whole byte', () => {
		expect(parseMemoryInputBytes('1.1', 'GiB')).toBe(1181116006);
		expect(parseMemoryInputBytes('4.2', 'GiB')).toBe(4509715661);
		expect(parseMemoryInputBytes('1.5', 'MiB')).toBe(1572864);
		expect(parseMemoryInputBytes('0.5', 'B')).toBe(1);
		expect(parseMemoryInputBytes('0.4', 'B')).toBeNull();
		expect(parseMemoryInputBytes('1025', 'GiB')).toBeNull();
		expect(parseMemoryInputBytes('', 'GiB')).toBeNull();
	});

	it('parses CPU counts and rejects invalid values', () => {
		expect(parseCpuCount('2')).toBe(2);
		expect(parseCpuCount(' 4 ')).toBe(4);
		expect(parseCpuCount('0')).toBeNull();
		expect(parseCpuCount('1.5')).toBeNull();
		expect(parseCpuCount('-1')).toBeNull();
		expect(parseCpuCount('')).toBeNull();
	});
});

describe('vm-hardware resize payload', () => {
	it('builds partial payloads with only changed dimensions', () => {
		expect(buildResizeVmPayload('vm-1', { cpuCount: 4 })).toEqual({
			vm_id: 'vm-1',
			cpu_count: 4
		});
		expect(buildResizeVmPayload('vm-1', { memoryBytes: 8 * 1024 ** 3 })).toEqual({
			vm_id: 'vm-1',
			memory_bytes: 8 * 1024 ** 3
		});
		expect(buildResizeVmPayload('vm-1', { cpuCount: 4, memoryBytes: 8 * 1024 ** 3 }, 7)).toEqual({
			vm_id: 'vm-1',
			cpu_count: 4,
			memory_bytes: 8 * 1024 ** 3,
			expected_generation: 7
		});
	});

	it('includes expected_generation only when it is a valid non-negative integer', () => {
		expect(buildResizeVmPayload('vm-1', { cpuCount: 4 }, 7)).toMatchObject({
			expected_generation: 7
		});
		expect(buildResizeVmPayload('vm-1', { cpuCount: 4 }, 0)).toMatchObject({
			expected_generation: 0
		});
		for (const generation of [undefined, null, Number.NaN, Infinity, 1.5, -1, '7', {}]) {
			const payload = buildResizeVmPayload('vm-1', { cpuCount: 4 }, generation);
			expect(payload).toEqual({ vm_id: 'vm-1', cpu_count: 4 });
			expect(payload && 'expected_generation' in payload).toBe(false);
		}
		expect(validExpectedGeneration(7)).toBe(true);
		expect(validExpectedGeneration(0)).toBe(true);
		expect(validExpectedGeneration(-1)).toBe(false);
		expect(validExpectedGeneration(1.5)).toBe(false);
		expect(validExpectedGeneration('7')).toBe(false);
	});

	it('fails closed for invalid payload inputs', () => {
		expect(buildResizeVmPayload('', { cpuCount: 4 })).toBeNull();
		expect(buildResizeVmPayload('vm-1', {})).toBeNull();
		expect(buildResizeVmPayload('vm-1', { cpuCount: 0 })).toBeNull();
		expect(buildResizeVmPayload('vm-1', { cpuCount: 1.5 })).toBeNull();
		expect(buildResizeVmPayload('vm-1', { memoryBytes: 0 })).toBeNull();
		expect(buildResizeVmPayload('vm-1', { memoryBytes: MAX_MEMORY_BYTES + 1 })).toBeNull();
	});

	it('sends both dimensions when both change and includes a valid generation', () => {
		const result = validateComputeChange(
			'vm-1',
			CURRENT,
			{ cpu: '4', memoryQuantity: '8', memoryUnit: 'GiB' },
			7
		);
		expect(result).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				cpu_count: 4,
				memory_bytes: 8 * 1024 ** 3,
				expected_generation: 7
			}
		});
	});

	it('submits only cpu_count for a CPU-only change under BFF partial semantics', () => {
		const result = validateComputeChange(
			'vm-1',
			CURRENT,
			{ cpu: '4', memoryQuantity: '4', memoryUnit: 'GiB' },
			7
		);
		expect(result).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				cpu_count: 4,
				expected_generation: 7
			}
		});
	});

	it('submits only memory_bytes for a memory-only change under BFF partial semantics', () => {
		const result = validateComputeChange(
			'vm-1',
			CURRENT,
			{ cpu: '2', memoryQuantity: '8', memoryUnit: 'GiB' },
			7
		);
		expect(result).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				memory_bytes: 8 * 1024 ** 3,
				expected_generation: 7
			}
		});
	});

	it.each(['4.0 GiB', '512.0 MiB', '4.0 KiB', '100 B', '4.2 GiB'])(
		'omits untouched memory for %s even if the summary is rounded',
		(summary) => {
			const memoryInput = memoryInputFromSummary(summary);
			const result = validateComputeChange(
				'vm-1',
				{ cpu: '2', memory: summary },
				{ cpu: '4', memoryQuantity: memoryInput.quantity, memoryUnit: memoryInput.unit },
				undefined
			);
			expect(result).toEqual({ ok: true, payload: { vm_id: 'vm-1', cpu_count: 4 } });
		}
	);

	it('rounds common decimal memory entries before validation and submission', () => {
		expect(
			validateComputeChange(
				'vm-1',
				CURRENT,
				{ cpu: '2', memoryQuantity: '4.2', memoryUnit: 'GiB' },
				7
			)
		).toEqual({
			ok: true,
			payload: { vm_id: 'vm-1', memory_bytes: 4509715661, expected_generation: 7 }
		});
		expect(
			validateComputeChange(
				'vm-1',
				CURRENT,
				{ cpu: '4', memoryQuantity: '1.1', memoryUnit: 'GiB' },
				7
			)
		).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				cpu_count: 4,
				memory_bytes: 1181116006,
				expected_generation: 7
			}
		});
	});

	it.each(['', '4 GB', 'not-a-size'])(
		'allows a CPU-only edit when summary memory %j is unparseable and the field stays blank',
		(memory) => {
			expect(memoryInputFromSummary(memory)).toEqual({ quantity: '', unit: 'GiB' });
			expect(
				validateComputeChange(
					'vm-1',
					{ cpu: '2', memory },
					{ cpu: '4', memoryQuantity: '', memoryUnit: 'GiB' },
					7
				)
			).toEqual({
				ok: true,
				payload: { vm_id: 'vm-1', cpu_count: 4, expected_generation: 7 }
			});
			expect(
				validateComputeChange(
					'vm-1',
					{ cpu: '2', memory },
					{ cpu: '2', memoryQuantity: '', memoryUnit: 'GiB' },
					7
				)
			).toEqual({ ok: false, error: NO_COMPUTE_CHANGE_ERROR });
			expect(
				validateComputeChange(
					'vm-1',
					{ cpu: '2', memory },
					{ cpu: '4', memoryQuantity: '0', memoryUnit: 'GiB' },
					7
				)
			).toMatchObject({ ok: false, error: 'Memory must be between 1 byte and 1 TiB.' });
			expect(
				validateComputeChange(
					'vm-1',
					{ cpu: '2', memory },
					{ cpu: '2', memoryQuantity: '1.1', memoryUnit: 'GiB' },
					7
				)
			).toEqual({
				ok: true,
				payload: { vm_id: 'vm-1', memory_bytes: 1181116006, expected_generation: 7 }
			});
		}
	);

	it('rejects a no-op submit, including equivalent unit representations', () => {
		expect(
			validateComputeChange(
				'vm-1',
				CURRENT,
				{ cpu: '2', memoryQuantity: '4', memoryUnit: 'GiB' },
				7
			)
		).toEqual({ ok: false, error: NO_COMPUTE_CHANGE_ERROR });
		expect(
			validateComputeChange(
				'vm-1',
				CURRENT,
				{ cpu: '2', memoryQuantity: '4096', memoryUnit: 'MiB' },
				7
			)
		).toEqual({ ok: false, error: NO_COMPUTE_CHANGE_ERROR });
		expect(NO_COMPUTE_CHANGE_ERROR).toBe('Enter a different vCPU or memory value.');
	});

	it('never blocks submission when expected_generation is absent or malformed', () => {
		for (const generation of [undefined, null, Number.NaN, Infinity, 1.5, -1, '7']) {
			const result = validateComputeChange(
				'vm-1',
				CURRENT,
				{ cpu: '4', memoryQuantity: '4', memoryUnit: 'GiB' },
				generation
			);
			expect(result).toEqual({ ok: true, payload: { vm_id: 'vm-1', cpu_count: 4 } });
			if (result.ok) expect('expected_generation' in result.payload).toBe(false);
		}
	});

	it('rejects invalid CPU, memory, and range inputs', () => {
		for (const cpu of ['', '0', '1.5', '-1']) {
			expect(
				validateComputeChange('vm-1', CURRENT, {
					cpu,
					memoryQuantity: '8',
					memoryUnit: 'GiB'
				})
			).toMatchObject({ ok: false, error: 'vCPU must be a positive whole number.' });
		}
		for (const [quantity, unit] of [
			['', 'GiB'],
			['0', 'GiB'],
			['0.4', 'B'],
			['1025', 'GiB'],
			['1099511627777', 'B']
		] as Array<[string, MemoryUnit]>) {
			expect(
				validateComputeChange('vm-1', CURRENT, { cpu: '4', memoryQuantity: quantity, memoryUnit: unit })
			).toMatchObject({ ok: false, error: 'Memory must be between 1 byte and 1 TiB.' });
		}
		expect(validateComputeChange('', CURRENT, { cpu: '4', memoryQuantity: '4', memoryUnit: 'GiB' })).toEqual({
			ok: false,
			error: 'Missing instance identifier.'
		});
	});
});
