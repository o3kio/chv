import { describe, expect, it, afterEach, vi } from 'vitest';
import { deleteSidebarInstance } from './sidebar-instance-operations.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { deleteVm } from '#lib/bff/vms.ts';

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn()
}));
vi.mock('#lib/bff/vms.ts', () => ({
	deleteVm: vi.fn(),
	mutateVm: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'token')
}));

describe('sidebar instance operations', () => {
	afterEach(() => {
		vi.clearAllMocks();
	});

	it('reports sidebar deletion as accepted, not completed', async () => {
		vi.mocked(deleteVm).mockResolvedValue({ accepted: true, task_id: 'task-1' } as never);
		vi.mocked(mutateWithRefresh).mockResolvedValue({ accepted: true } as never);
		const inst = {
			id: 'vm-1',
			name: 'web-server',
			nodeId: 'node-1',
			status: 'running' as const
		};

		await expect(deleteSidebarInstance(inst)).resolves.toBe(true);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['vms:'],
				successMessage: 'Delete accepted for web-server',
				errorMessage: 'Delete failed',
				operation: expect.objectContaining({
					action: 'DeleteVm',
					targetKind: 'vm',
					targetId: 'vm-1',
					targetLabel: 'web-server'
				})
			})
		);
	});
});
