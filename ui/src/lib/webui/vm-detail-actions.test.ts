import { afterEach, describe, expect, it, vi } from 'vitest';
import { migrateVmFromDetail } from './vm-detail-actions.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { mutateVm } from '#lib/bff/vms.ts';

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn()
}));
vi.mock('#lib/bff/vms.ts', () => ({
	deleteVm: vi.fn(),
	mutateVm: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredRole: vi.fn(() => 'admin'),
	getStoredToken: vi.fn(() => 'token')
}));

describe('vm detail operations', () => {
	afterEach(() => {
		vi.clearAllMocks();
	});

	it('retains the instance name as the migration outcome target label', async () => {
		vi.mocked(mutateVm).mockResolvedValue({ accepted: true, task_id: 'task-migrate-1' } as never);
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true } as never;
		});

		await expect(migrateVmFromDetail('vm-1', 'web-server', 'node-2')).resolves.toBe(true);
		expect(mutateVm).toHaveBeenCalledWith(
			{
				vm_id: 'vm-1',
				action: 'migrate',
				force: false,
				target_node_id: 'node-2',
				pause_first: true
			},
			'token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['vms:'],
				detailId: 'vm-1',
				successMessage: 'Migration of instance vm-1 accepted',
				errorMessage: 'Migration failed',
				operation: expect.objectContaining({
					action: 'MigrateVm',
					actionLabel: 'Migrate instance',
					targetKind: 'vm',
					targetId: 'vm-1',
					targetLabel: 'web-server',
					expectOperationReference: true
				})
			})
		);
	});
});
