import type { OperationContext } from './operation-outcome.ts';

export function networkOperationContext(
	action: 'create' | 'update',
	target: { id?: string; name?: string }
): Partial<OperationContext> {
	const creating = action === 'create';
	return {
		action: creating ? 'CreateNetwork' : 'UpdateNetwork',
		actionLabel: creating ? 'Create network' : 'Update network',
		targetKind: 'network',
		targetId: target.id,
		targetLabel: target.name?.trim() || target.id,
		allowMissingOperationReference: true
	};
}
