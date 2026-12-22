import { describe, expect, it } from 'vitest';
import { createVmOperationContext, vmOperationContext } from './vm-operation-context.ts';

describe('vm operation context vocabulary', () => {
	it('uses canonical instance action labels from operator vocabulary', () => {
		const labels: Record<string, string> = {
			delete: 'Delete instance',
			start: 'Start instance',
			pause: 'Pause instance',
			resume: 'Resume instance',
			stop: 'Shutdown instance',
			shutdown: 'Shutdown instance',
			poweroff: 'Power off instance',
			forceoff: 'Power off instance',
			restart: 'Restart instance',
			reboot: 'Restart instance',
			migrate: 'Migrate instance'
		};

		for (const [action, label] of Object.entries(labels)) {
			const context = vmOperationContext(action, { id: 'vm-1', name: 'web-1' });
			expect(context.actionLabel).toBe(label);
			expect(context.actionLabel).not.toMatch(/\bVM\b/);
			expect(context.targetKind).toBe('vm');
			expect(context.targetId).toBe('vm-1');
			expect(context.targetLabel).toBe('web-1');
			expect(context.expectOperationReference).toBe(true);
		}
	});

	it('uses the canonical instance label for create operations', () => {
		const context = createVmOperationContext(' demo-ok ');
		expect(context.action).toBe('CreateVm');
		expect(context.actionLabel).toBe('Create instance');
		expect(context.targetLabel).toBe('demo-ok');
		expect(context.expectOperationReference).toBe(true);
	});
});
