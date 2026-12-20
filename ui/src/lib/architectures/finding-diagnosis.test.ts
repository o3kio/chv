import { describe, expect, it } from 'vitest';
import {
	DEFAULT_SCHEMA_EVIDENCE,
	deriveSchemaEvidence,
	diagnoseFinding,
	formatSchemaEvidence
} from './finding-diagnosis.ts';
import type { Finding } from '#lib/bff/architectures.ts';

const FINDING: Finding = {
	severity: 'error',
	code: 'INSUFFICIENT_MEMORY',
	message: 'host lacks 32GB RAM',
	path: 'instances[0].memory_mb',
	resource_ref: 'instances/web',
	blocking: true,
	suggestion: null
};

describe('finding-diagnosis', () => {
	it('derives schema/version evidence from YAML and architecture version', () => {
		const yaml = 'apiVersion: chv.kubedo.io/v1beta1\nkind: CHVArchitecture\nmetadata:\n  name: test\n';
		expect(deriveSchemaEvidence(yaml, 4)).toEqual({
			apiVersion: 'chv.kubedo.io/v1beta1',
			kind: 'CHVArchitecture',
			architectureVersion: 4
		});
	});

	it('falls back to default schema when YAML is missing', () => {
		expect(deriveSchemaEvidence(null, 2)).toEqual({
			...DEFAULT_SCHEMA_EVIDENCE,
			architectureVersion: 2
		});
	});

	it('formats schema evidence with kind, apiVersion and version', () => {
		expect(
			formatSchemaEvidence({
				apiVersion: 'chv.kubedo.io/v1alpha1',
				kind: 'CHVArchitecture',
				architectureVersion: 3
			})
		).toBe('CHVArchitecture · chv.kubedo.io/v1alpha1 · architecture v3');
	});

	it('diagnoses a known code with plain cause, safe step and exact diagnostic', () => {
		const diagnosis = diagnoseFinding(FINDING, {
			apiVersion: 'chv.kubedo.io/v1alpha1',
			kind: 'CHVArchitecture',
			architectureVersion: 1
		});
		expect(diagnosis.cause).toContain('does not have enough available memory');
		expect(diagnosis.safeStep).toContain('Reduce instance memory');
		expect(diagnosis.diagnostic).toBe(
			'INSUFFICIENT_MEMORY @ instances[0].memory_mb · instances/web'
		);
		expect(diagnosis.schemaEvidence.architectureVersion).toBe(1);
	});

	it('prefers an explicit server suggestion over the fallback safe step', () => {
		const diagnosis = diagnoseFinding({ ...FINDING, suggestion: 'choose another host' });
		expect(diagnosis.safeStep).toBe('choose another host');
	});

	it('provides a generic diagnosis for unknown codes without inventing fields', () => {
		const diagnosis = diagnoseFinding({
			...FINDING,
			code: 'NEW_VALIDATOR_CODE',
			path: '',
			resource_ref: null,
			suggestion: null
		});
		expect(diagnosis.cause).toContain('NEW_VALIDATOR_CODE');
		expect(diagnosis.safeStep).toMatch(/review the highlighted resource/i);
		expect(diagnosis.diagnostic).toBe('NEW_VALIDATOR_CODE @ (topology)');
	});
});
