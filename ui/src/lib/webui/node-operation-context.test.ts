import { describe, expect, it } from 'vitest';
import { ACTION_LABELS } from '#lib/shell/operator-vocabulary.ts';
import { nodeActionLabel, nodeOperationContext } from './node-operation-context.ts';

describe('node operation context vocabulary', () => {
	it('maps node action ids to canonical host action labels', () => {
		expect(nodeActionLabel('drain')).toBe(ACTION_LABELS.drainHost);
		expect(nodeActionLabel('enter_maintenance')).toBe(ACTION_LABELS.enterMaintenance);
		expect(nodeActionLabel('exit_maintenance')).toBe(ACTION_LABELS.exitMaintenance);
		expect(nodeActionLabel('pause_scheduling')).toBe(ACTION_LABELS.pauseScheduling);
		expect(nodeActionLabel('resume_scheduling')).toBe(ACTION_LABELS.resumeScheduling);
		expect(nodeActionLabel('remove')).toBe(ACTION_LABELS.removeHost);
	});

	it('builds a host operation context without leaking raw action ids as labels', () => {
		const context = nodeOperationContext('enter_maintenance', {
			id: 'node-1',
			name: 'hv-01'
		});
		expect(context).toMatchObject({
			action: 'enter_maintenance',
			actionLabel: 'Enter maintenance',
			targetKind: 'node',
			targetId: 'node-1',
			targetLabel: 'hv-01'
		});
		expect(context.actionLabel).not.toContain('_');
	});

	it('humanizes unknown future action ids as a safe fallback', () => {
		expect(nodeActionLabel('Future_Node_Action')).toBe('future node action');
	});
});
