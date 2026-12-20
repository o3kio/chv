import { describe, expect, it } from 'vitest';
import {
	formatAcceptedMessage,
	formatAmbiguousMessage,
	formatAcceptedWithoutReferenceMessage,
	formatRefreshFailureMessage,
	formatTerminalMessage,
	normalizeMutationResponse,
	normalizeRecordedStatus,
	operationLink,
	operationRetryGuidance
} from './operation-outcome.ts';
import { sanitizeDiagnosticText } from './task-detail.ts';

describe('operation-outcome normalization', () => {
	it('normalizes the canonical create task_id response into an operation reference', () => {
		const normalized = normalizeMutationResponse({
			accepted: true,
			task_id: 'op-create-1',
			vm_id: 'vm-1',
			summary: "Creating VM 'web'",
			next_refresh_path: '/api/v1/tasks/op-create-1'
		});
		expect(normalized.disposition).toBe('operation');
		expect(normalized.accepted).toBe(true);
		expect(normalized.operation?.operationId).toBe('op-create-1');
		expect(normalized.operation?.refreshPath).toBe('/api/v1/tasks/op-create-1');
		expect(normalized.recordedState).toBe('accepted-running');
	});

	it('normalizes the legacy create operation_id/status shape without inventing ids', () => {
		const normalized = normalizeMutationResponse({
			vm_id: 'vm-1',
			operation_id: 'op-legacy-1',
			status: 'Accepted'
		});
		expect(normalized.disposition).toBe('operation');
		expect(normalized.operation?.operationId).toBe('op-legacy-1');
		expect(normalized.recordedState).toBe('accepted-running');
	});

	it('treats an already-terminal recorded_status replay as authoritative terminal evidence', () => {
		const normalized = normalizeMutationResponse({
			accepted: true,
			task_id: 'op-del-1',
			vm_id: 'vm-1',
			recorded_status: 'Succeeded',
			summary: "Deleting VM 'vm-1'"
		});
		expect(normalized.disposition).toBe('operation');
		expect(normalized.recordedState).toBe('terminal-success');
		expect(normalized.recordedStatus).toBe('Succeeded');
	});

	it('marks an explicit accepted:false response as rejected', () => {
		const normalized = normalizeMutationResponse({
			accepted: false,
			error_code: 'VM_BUSY',
			error_message: 'VM is busy',
			task_id: null
		});
		expect(normalized.disposition).toBe('rejected');
		expect(normalized.accepted).toBe(false);
		expect(normalized.errorCode).toBe('VM_BUSY');
		expect(normalized.errorMessage).toBe('VM is busy');
	});

	it('classifies accepted responses without an operation reference as missing', () => {
		const normalized = normalizeMutationResponse({ accepted: true, vm_id: 'vm-1' });
		expect(normalized.disposition).toBe('missing-operation-reference');
		expect(normalized.operation).toBeUndefined();
	});

	it('classifies legacy no-task-id responses as accepted-without-reference only when allowed', () => {
		const raw = { accepted: true, task_id: null, network_id: 'net-1', summary: 'Creating network' };
		expect(normalizeMutationResponse(raw).disposition).toBe('missing-operation-reference');
		expect(
			normalizeMutationResponse(raw, { allowMissingOperationReference: true }).disposition
		).toBe('accepted-without-reference');
	});

	it('maps terminal status spellings strictly', () => {
		expect(normalizeRecordedStatus('Succeeded')).toBe('terminal-success');
		expect(normalizeRecordedStatus('Completed')).toBe('terminal-success');
		expect(normalizeRecordedStatus('Failed')).toBe('terminal-failure');
		expect(normalizeRecordedStatus('Rejected')).toBe('terminal-failure');
		expect(normalizeRecordedStatus('Conflict')).toBe('terminal-failure');
		expect(normalizeRecordedStatus('Stale')).toBe('terminal-failure');
		expect(normalizeRecordedStatus('Cancelled')).toBe('terminal-cancelled');
		expect(normalizeRecordedStatus('Accepted')).toBe('accepted-running');
		expect(normalizeRecordedStatus('RetryPending')).toBe('accepted-running');
		expect(normalizeRecordedStatus('retry_pending')).toBe('accepted-running');
		expect(normalizeRecordedStatus('AwaitingOperatorInput')).toBe('accepted-running');
		expect(normalizeRecordedStatus('awaiting_operator_input')).toBe('accepted-running');
		expect(normalizeRecordedStatus('nonsense')).toBe('unknown');
	});

	it('formats accepted copy as pending with target and task link, never deleted', () => {
		const message = formatAcceptedMessage(
			{ action: 'DeleteVm', actionLabel: 'Delete VM', targetLabel: 'web-1' },
			'op-del-1'
		);
		expect(message).toContain('accepted');
		expect(message).toContain('web-1');
		expect(message).toContain('op-del-1');
		expect(message.toLowerCase()).not.toContain('deleted');
		expect(operationLink('op-1')).toEqual({
			href: '/tasks/op-1',
			label: 'View task'
		});
	});

	it('does not repeat a server summary that claims deletion on accepted-without-reference responses', () => {
		const normalized = normalizeMutationResponse(
			{ accepted: true, snapshot_id: 'snap-1', summary: 'Snapshot snap-1 deleted' },
			{ allowMissingOperationReference: true, actionLabel: 'Delete snapshot', targetLabel: 'vm-1/snap-1' }
		);
		expect(normalized.disposition).toBe('accepted-without-reference');
		const message = formatAcceptedWithoutReferenceMessage({
			action: 'DeleteSnapshot',
			actionLabel: 'Delete snapshot',
			targetLabel: 'vm-1/snap-1'
		});
		expect(message).toContain('accepted');
		expect(message).toContain('vm-1/snap-1');
		expect(message.toLowerCase()).not.toContain('deleted');
	});

	it('formats ambiguous outcomes with the code and specific cause while keeping reconcile guidance', () => {
		const message = formatAmbiguousMessage(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'specific timeout detail',
			'NET_TIMEOUT'
		);
		expect(message).toContain('[NET_TIMEOUT]');
		expect(message).toContain('specific timeout detail');
		expect(message).toContain('No success or failure is confirmed');
		expect(message).toContain('reconcile before retrying');
	});

	it('formats terminal failures with recorded code, message and target', () => {
		const message = formatTerminalMessage(
			{ action: 'StartVm', actionLabel: 'Start VM', targetLabel: 'web-1' },
			'op-start-1',
			{
				state: 'terminal-failure',
				recordedStatus: 'Failed',
				errorCode: 'AGENT_REJECTED',
				errorMessage: 'vm.sock refused boot'
			}
		);
		expect(message).toContain('Failed');
		expect(message).toContain('web-1');
		expect(message).toContain('op-start-1');
		expect(message).toContain('AGENT_REJECTED');
		expect(message).toContain('vm.sock refused boot');
	});

	it('retains recorded cause and target for terminal cancellation', () => {
		const message = formatTerminalMessage(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-cancel-1',
			{
				state: 'terminal-cancelled',
				recordedStatus: 'Cancelled',
				errorCode: 'OPERATOR_CANCELLED',
				errorMessage: 'cancelled by operator'
			}
		);
		expect(message).toContain('Cancelled');
		expect(message).toContain('web-1');
		expect(message).toContain('op-cancel-1');
		expect(message).toContain('OPERATOR_CANCELLED');
		expect(message).toContain('cancelled by operator');
	});

	it('gives safe retry guidance for pending, failed, ambiguous and rejected outcomes', () => {
		expect(operationRetryGuidance('accepted-running')).toContain('Wait for a terminal result');
		expect(operationRetryGuidance('terminal-failure')).toContain('confirm no duplicate resource');
		expect(operationRetryGuidance('ambiguous')).toContain('before retrying');
		expect(operationRetryGuidance('rejected')).toContain('no operation was accepted');
		expect(operationRetryGuidance('terminal-success')).toBe('');
	});

	it('keeps UI-generated guidance and reconciliation copy intact through diagnostic sanitization', () => {
		const ctx = { action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' };
		const guidedPhases = [
			'submitting',
			'accepted-running',
			'terminal-failure',
			'terminal-cancelled',
			'refresh-unknown',
			'ambiguous',
			'rejected'
		];
		const copy = [
			...guidedPhases.map((phase) => operationRetryGuidance(phase)),
			formatRefreshFailureMessage(ctx, 'op-1', 'inventory 503'),
			formatAmbiguousMessage(ctx, 'inventory 503'),
			'Task op-1 was not found. Inspect task history before retrying.',
			'The operation completed successfully. No retry is needed.',
			'Request was accepted or completed, but state refresh failed. Displayed data may be stale, so reconcile before retrying.',
			'State refresh failed: inventory 503. Displayed data may be stale, so reconcile before retrying.',
			'Request completed after the session changed. Response discarded.'
		];
		for (const text of copy) {
			const cleaned = sanitizeDiagnosticText(text);
			expect(cleaned).toBe(text);
			expect(cleaned).not.toContain('[redacted environment dump]');
		}
		const acceptedGuidance = operationRetryGuidance('accepted-running');
		expect(acceptedGuidance).toContain('Wait for a terminal result before retrying');
		expect(acceptedGuidance).not.toContain(';');
		const ambiguousGuidance = operationRetryGuidance('ambiguous');
		expect(ambiguousGuidance).toContain('The outcome is unknown');
		expect(ambiguousGuidance).toContain('Check task history and current inventory before retrying');
		expect(ambiguousGuidance).not.toContain(';');
	});
});
