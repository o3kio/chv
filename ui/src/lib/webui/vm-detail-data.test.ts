import { cleanup, render, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { tick } from 'svelte';

vi.mock('$app/env', () => ({ browser: false }));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));
vi.mock('#lib/bff/vms.ts', () => ({
	getVmBootLog: vi.fn(),
	getVmConsoleUrl: vi.fn()
}));
vi.mock('#lib/bff/events.ts', () => ({
	listVmEvents: vi.fn()
}));
vi.mock('#lib/bff/snapshots.ts', () => ({
	listVmSnapshots: vi.fn()
}));

import { listVmSnapshots } from '#lib/bff/snapshots.ts';
import type { VmDetailDataController } from './vm-detail-data.svelte.ts';
import VmDetailDataHarness from '../../../tests/support/VmDetailDataHarness.svelte';

describe('VmDetailDataController snapshot loading', () => {
	let controller: VmDetailDataController | undefined;

	beforeEach(() => {
		vi.clearAllMocks();
		controller = undefined;
		vi.mocked(listVmSnapshots).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 20, total_items: 0 }
		});
	});

	afterEach(() => {
		controller?.destroy();
		cleanup();
	});

	it('reloads on entering the snapshots tab or switching VMs, but not on detail replacement', async () => {
		const onReady = (value: VmDetailDataController) => {
			controller = value;
		};
		const { rerender } = render(VmDetailDataHarness, {
			props: { detail: { vmId: 'vm-1', tab: 'summary' }, onReady }
		});
		await tick();
		expect(listVmSnapshots).not.toHaveBeenCalled();

		await rerender({ detail: { vmId: 'vm-1', tab: 'snapshots' }, onReady });
		await waitFor(() => expect(listVmSnapshots).toHaveBeenCalledTimes(1));
		expect(listVmSnapshots).toHaveBeenLastCalledWith({ vm_id: 'vm-1' }, 'test-token');

		// Detail polls/mutation refreshes replace the detail object with the same
		// VM and tab; that must not trigger another snapshot reload.
		await rerender({ detail: { vmId: 'vm-1', tab: 'snapshots' }, onReady });
		await tick();
		await new Promise((resolve) => setTimeout(resolve, 0));
		expect(listVmSnapshots).toHaveBeenCalledTimes(1);

		await rerender({ detail: { vmId: 'vm-2', tab: 'snapshots' }, onReady });
		await waitFor(() => expect(listVmSnapshots).toHaveBeenCalledTimes(2));
		expect(listVmSnapshots).toHaveBeenLastCalledWith({ vm_id: 'vm-2' }, 'test-token');

		await rerender({ detail: { vmId: 'vm-2', tab: 'summary' }, onReady });
		await tick();
		await rerender({ detail: { vmId: 'vm-2', tab: 'snapshots' }, onReady });
		await waitFor(() => expect(listVmSnapshots).toHaveBeenCalledTimes(3));
		expect(listVmSnapshots).toHaveBeenLastCalledWith({ vm_id: 'vm-2' }, 'test-token');
	});
});
