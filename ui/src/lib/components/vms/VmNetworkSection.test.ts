import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/vms.ts', () => ({
	attachVmNic: vi.fn(),
	detachVmNic: vi.fn(),
	replaceVmNic: vi.fn(),
	resizeVm: vi.fn()
}));

vi.mock('#lib/bff/networks.ts', () => ({
	listNetworks: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));

import { listNetworks } from '#lib/bff/networks.ts';
import { attachVmNic, detachVmNic, replaceVmNic } from '#lib/bff/vms.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import { NETWORK_ATTACHMENT_DISABLED_REASON } from '#lib/webui/vm-network.ts';
import VmNetworkSection from './VmNetworkSection.svelte';
import VmNetworkAttachmentDialog from './VmNetworkAttachmentDialog.svelte';

const NIC = {
	nic_id: 'nic-a',
	network_id: 'net-1',
	network_name: 'default-net',
	mac_address: '02:00:00:00:00:01',
	ip_address: '10.0.0.5',
	nic_model: 'virtio',
	addressing_mode: 'internal'
};

const NETWORKS = {
	items: [
		{ network_id: 'net-1', name: 'default-net' },
		{ network_id: 'net-2', name: 'app-net' }
	],
	page: { page: 1, page_size: 50, total_items: 2 },
	filters: { applied: {} }
};

function accepted(taskId: string) {
	return {
		accepted: true,
		task_id: taskId,
		vm_id: 'vm-1',
		attachment_id: 'nic-a',
		nic_id: 'nic-a',
		network_id: 'net-1',
		summary: 'accepted',
		next_refresh_path: `/v1/tasks/${taskId}`
	};
}

function renderSection(overrides: Record<string, unknown> = {}) {
	return render(VmNetworkSection, {
		props: {
			vmId: 'vm-1',
			vmName: 'web-server',
			nics: [NIC],
			desiredPowerState: 'Stopped',
			runtimeStatus: 'Stopped',
			explicitObservedPowerState: 'Stopped',
			...overrides
		}
	});
}

describe('VmNetworkSection', () => {
	beforeEach(() => {
		vi.mocked(listNetworks).mockReset().mockResolvedValue(NETWORKS);
		vi.mocked(attachVmNic).mockReset().mockResolvedValue(accepted('task-attach'));
		vi.mocked(detachVmNic).mockReset().mockResolvedValue(accepted('task-detach'));
		vi.mocked(replaceVmNic).mockReset().mockResolvedValue(accepted('task-replace'));
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	it('lists attached NICs with the shared attachment truth and adds a NIC with optional MAC', async () => {
		renderSection();
		const section = screen.getByRole('heading', { name: 'Network' }).closest('section')!;
		expect(within(section).getByRole('link', { name: 'default-net' }).getAttribute('href')).toBe(
			'/networks/net-1'
		);
		expect(within(section).getByText('02:00:00:00:00:01')).toBeTruthy();

		await fireEvent.click(within(section).getByTestId('network-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add NIC' });
		const select = within(dialog).getByLabelText('Network') as HTMLSelectElement;
		await waitFor(() => expect(within(select).getByText('app-net')).toBeTruthy());
		await fireEvent.change(select, { target: { value: 'net-2' } });
		await fireEvent.input(within(dialog).getByLabelText(/MAC address/), {
			target: { value: '02:AA:BB:CC:DD:EE' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add NIC' }));

		await waitFor(() =>
			expect(attachVmNic).toHaveBeenCalledWith(
				{
					vm_id: 'vm-1',
					network_id: 'net-2',
					attachment_id: 'vm-1-net-2',
					mac_address: '02:aa:bb:cc:dd:ee'
				},
				'test-token'
			)
		);
		await waitFor(() =>
			expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith({
				patterns: ['vms:'],
				sidebar: true,
				detailId: 'vm-1',
				delayMs: undefined
			})
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('generates a distinct attachment id when adding a second NIC on the same network', async () => {
		renderSection({
			nics: [
				NIC,
				{ ...NIC, nic_id: 'vm-1-net-2', network_id: 'net-2', network_name: 'app-net' }
			]
		});
		await fireEvent.click(screen.getByTestId('network-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add NIC' });
		const select = within(dialog).getByLabelText('Network') as HTMLSelectElement;
		await waitFor(() => expect(within(select).getByText('app-net')).toBeTruthy());
		await fireEvent.change(select, { target: { value: 'net-2' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add NIC' }));

		await waitFor(() =>
			expect(attachVmNic).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', network_id: 'net-2', attachment_id: 'vm-1-net-2-2' },
				'test-token'
			)
		);
	});

	it('supports explicit NIC id recovery when deterministic derivation is exhausted', async () => {
		const base = 'vm-1-net-2';
		const dense = [
			base,
			...Array.from({ length: 10_000 - 1 }, (_, index) => `${base}-${index + 2}`)
		];
		render(VmNetworkAttachmentDialog, {
			props: {
				open: true,
				mode: 'attach',
				vmId: 'vm-1',
				vmName: 'web-server',
				existingAttachmentIds: dense
			}
		});
		const dialog = await screen.findByRole('dialog', { name: 'Add NIC' });
		const select = within(dialog).getByLabelText('Network') as HTMLSelectElement;
		await waitFor(() => expect(within(select).getByText('app-net')).toBeTruthy());
		await fireEvent.change(select, { target: { value: 'net-2' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add NIC' }));
		await waitFor(() =>
			expect(within(dialog).getByTestId('network-attachment-error').textContent).toContain(
				'supply an explicit NIC id'
			)
		);
		expect(attachVmNic).not.toHaveBeenCalled();
		await fireEvent.input(within(dialog).getByTestId('network-attachment-id-input'), {
			target: { value: 'custom-recovery-nic' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add NIC' }));
		await waitFor(() =>
			expect(attachVmNic).toHaveBeenCalledWith(
				{
					vm_id: 'vm-1',
					network_id: 'net-2',
					attachment_id: 'custom-recovery-nic'
				},
				'test-token'
			)
		);
	});

	it('reuses the pending explicit attachment id on retry even after an id is observed', async () => {
		vi.mocked(attachVmNic)
			.mockRejectedValueOnce(new Error('temporary network failure'))
			.mockResolvedValueOnce(accepted('task-attach-retry'));
		const view = renderSection();
		await fireEvent.click(screen.getByTestId('network-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add NIC' });
		const select = within(dialog).getByLabelText('Network') as HTMLSelectElement;
		await waitFor(() => expect(within(select).getByText('app-net')).toBeTruthy());
		await fireEvent.change(select, { target: { value: 'net-2' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add NIC' }));
		await waitFor(() => expect(attachVmNic).toHaveBeenCalledTimes(1));
		await waitFor(() =>
			expect(within(dialog).getByTestId('network-attachment-error').textContent).toContain(
				'temporary network failure'
			)
		);

		// Simulate an ambiguous first request whose accepted NIC appears after
		// refresh: the explicit pending id must be reused instead of re-derived.
		await view.rerender({
			vmId: 'vm-1',
			vmName: 'web-server',
			nics: [
				NIC,
				{ ...NIC, nic_id: 'vm-1-net-2', network_id: 'net-2', network_name: 'app-net' }
			],
			desiredPowerState: 'Stopped',
			runtimeStatus: 'Stopped',
			explicitObservedPowerState: 'Stopped'
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add NIC' }));
		await waitFor(() => expect(attachVmNic).toHaveBeenCalledTimes(2));
		expect(vi.mocked(attachVmNic).mock.calls[0][0]).toEqual({
			vm_id: 'vm-1',
			network_id: 'net-2',
			attachment_id: 'vm-1-net-2'
		});
		expect(vi.mocked(attachVmNic).mock.calls[1][0]).toEqual({
			vm_id: 'vm-1',
			network_id: 'net-2',
			attachment_id: 'vm-1-net-2'
		});
	});

	it('changes network through the single replace operation', async () => {
		renderSection();
		await fireEvent.click(screen.getByTestId('network-replace-nic-a'));
		const dialog = await screen.findByRole('dialog', { name: 'Change network' });
		const select = within(dialog).getByLabelText('Network') as HTMLSelectElement;
		await waitFor(() => expect(select.value).toBe('net-1'));
		await waitFor(() => expect(within(select).getByText('app-net')).toBeTruthy());
		await fireEvent.change(select, { target: { value: 'net-2' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));

		await waitFor(() =>
			expect(replaceVmNic).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', attachment_id: 'nic-a', network_id: 'net-2' },
				'test-token'
			)
		);
		expect(attachVmNic).not.toHaveBeenCalled();
		expect(detachVmNic).not.toHaveBeenCalled();
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('removes a NIC only after confirmation', async () => {
		renderSection();
		await fireEvent.click(screen.getByTestId('network-remove-nic-a'));
		const dialog = await screen.findByRole('dialog', { name: 'Remove NIC' });
		expect(within(dialog).getByText(/nic-a/)).toBeTruthy();
		expect(detachVmNic).not.toHaveBeenCalled();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Remove NIC' }));

		await waitFor(() =>
			expect(detachVmNic).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', attachment_id: 'nic-a' },
				'test-token'
			)
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('disables Add, Change and Remove while running and shows the truthful reason', async () => {
		renderSection({
			desiredPowerState: 'Running',
			runtimeStatus: 'Running',
			explicitObservedPowerState: 'Running'
		});
		const section = screen.getByRole('heading', { name: 'Network' }).closest('section')!;
		const reason = within(section).getByTestId('network-actions-disabled-reason');
		expect(reason.textContent).toContain(NETWORK_ATTACHMENT_DISABLED_REASON);

		for (const testId of ['network-add', 'network-replace-nic-a', 'network-remove-nic-a']) {
			const button = within(section).getByTestId(testId);
			expect(button.getAttribute('aria-disabled')).toBe('true');
			await fireEvent.click(button);
		}
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(attachVmNic).not.toHaveBeenCalled();
		expect(replaceVmNic).not.toHaveBeenCalled();
		expect(detachVmNic).not.toHaveBeenCalled();
	});

	it('mirrors CP desired/observed stopped admission through the raw summary fields', async () => {
		// Desired Shutdown is not admitted by CP even when observed Shutdown.
		renderSection({
			desiredPowerState: 'Shutdown',
			runtimeStatus: 'Shutdown',
			explicitObservedPowerState: 'Shutdown'
		});
		const desiredSection = screen
			.getByRole('heading', { name: 'Network' })
			.closest('section')!;
		expect(within(desiredSection).getByTestId('network-add').getAttribute('aria-disabled')).toBe(
			'true'
		);
		expect(
			within(desiredSection).getByTestId('network-actions-disabled-reason').textContent
		).toContain(NETWORK_ATTACHMENT_DISABLED_REASON);
		cleanup();

		// Blank explicit observed falls back to runtime Shutdown (enabled).
		renderSection({
			desiredPowerState: 'Stopped',
			runtimeStatus: 'Shutdown',
			explicitObservedPowerState: '   '
		});
		const fallbackSection = screen
			.getByRole('heading', { name: 'Network' })
			.closest('section')!;
		expect(within(fallbackSection).getByTestId('network-add').getAttribute('aria-disabled')).toBeNull();
		expect(within(fallbackSection).queryByTestId('network-actions-disabled-reason')).toBeNull();
		cleanup();

		// Explicit unknown is absent, so runtime fallback qualifies; exact
		// lowercase vocabulary remains rejected.
		renderSection({
			desiredPowerState: 'Stopped',
			runtimeStatus: 'Stopped',
			explicitObservedPowerState: 'unknown'
		});
		let section = screen.getByRole('heading', { name: 'Network' }).closest('section')!;
		expect(within(section).getByTestId('network-add').getAttribute('aria-disabled')).toBeNull();
		expect(within(section).queryByTestId('network-actions-disabled-reason')).toBeNull();
		cleanup();

		renderSection({
			desiredPowerState: 'Stopped',
			runtimeStatus: 'Stopped',
			explicitObservedPowerState: 'stopped'
		});
		section = screen.getByRole('heading', { name: 'Network' }).closest('section')!;
		expect(within(section).getByTestId('network-add').getAttribute('aria-disabled')).toBe('true');
		cleanup();

		// Authority Failed/Pending always disables all network actions even
		// when explicit observed power says Stopped/Shutdown.
		for (const [runtime, explicit] of [
			['Failed', 'Stopped'],
			['Pending', 'Shutdown'],
			[' Failed ', 'Stopped']
		]) {
			renderSection({
				desiredPowerState: 'Stopped',
				runtimeStatus: runtime,
				explicitObservedPowerState: explicit
			});
			const authoritySection = screen
				.getByRole('heading', { name: 'Network' })
				.closest('section')!;
			for (const testId of [
				'network-add',
				'network-replace-nic-a',
				'network-remove-nic-a'
			]) {
				const button = within(authoritySection).getByTestId(testId);
				expect(button.getAttribute('aria-disabled')).toBe('true');
				await fireEvent.click(button);
			}
			expect(
				within(authoritySection).getByTestId('network-actions-disabled-reason').textContent
			).toContain(NETWORK_ATTACHMENT_DISABLED_REASON);
			expect(screen.queryByRole('dialog')).toBeNull();
			cleanup();
		}
	});
});
