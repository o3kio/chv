import { describe, expect, it } from 'vitest';
import { resolveContextMenuInstance, vmToTreeItem } from './instance-tree.ts';
import type { InstanceTreeItem, VM } from '#lib/api/types.ts';

function vm(overrides: Partial<VM> = {}): VM {
	return {
		id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		image_id: '',
		storage_pool_id: '',
		network_id: '',
		desired_state: 'running',
		actual_state: 'running',
		vcpu: 2,
		memory_mb: 4096,
		disk_path: '',
		seed_iso_path: '',
		workspace_path: '',
		...overrides
	};
}

describe('instance tree context menu resolution', () => {
	const fallback: InstanceTreeItem = {
		id: 'vm-1',
		name: 'web-server',
		nodeId: 'node-1',
		status: 'running'
	};

	it('derives the current instance status from live inventory updates', () => {
		expect(resolveContextMenuInstance('vm-1', fallback, [vm()])?.status).toBe('running');
		expect(
			resolveContextMenuInstance('vm-1', fallback, [vm({ actual_state: 'stopped' })])?.status
		).toBe('stopped');
		expect(
			resolveContextMenuInstance('vm-1', fallback, [vm({ actual_state: 'failed' })])?.status
		).toBe('error');
	});

	it('maps observed VM state and preserves the fallback when the VM is absent', () => {
		expect(vmToTreeItem(vm({ actual_state: 'paused' }))).toEqual({
			id: 'vm-1',
			name: 'web-server',
			nodeId: 'node-1',
			status: 'paused'
		});
		expect(resolveContextMenuInstance('vm-1', fallback, [])).toEqual(fallback);
		expect(resolveContextMenuInstance(null, fallback, [vm()])).toBeNull();
	});
});
