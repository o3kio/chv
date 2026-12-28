import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/vms.ts', () => ({
	attachVmIsoMedia: vi.fn(),
	detachVmIsoMedia: vi.fn(),
	updateVmBootOrder: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));

import { attachVmIsoMedia, detachVmIsoMedia, updateVmBootOrder } from '#lib/bff/vms.ts';
import type { MediaBootGate } from '#lib/bff/types.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import VmIsoMediaSection from './VmIsoMediaSection.svelte';

const MEDIA_PATH = '/srv/chv-media/install.iso';

function gate(overrides: Partial<MediaBootGate> = {}): MediaBootGate {
	return {
		iso_media_attach_capability: true,
		boot_order_ordering_capability: true,
		stopped: true,
		boot_mode: 'firmware',
		firmware_boot: true,
		direct_kernel_boot: false,
		iso_media_attach_supported: true,
		boot_order_supported: true,
		...overrides
	};
}

function mediaAttachment() {
	return {
		attachment_id: 'media-a',
		source_path: MEDIA_PATH,
		desired_status: 'Attached',
		read_only: true
	};
}

function accepted(taskId = 'task-media-1') {
	return {
		accepted: true,
		task_id: taskId,
		vm_id: 'vm-1',
		summary: 'ISO media change accepted',
		semantics: 'next-boot configuration only; not live device presence or boot success',
		stopped_vm_required: true
	};
}

function renderSection(props: Record<string, unknown> = {}) {
	return render(VmIsoMediaSection, {
		props: {
			vmId: 'vm-1',
			vmName: 'web-server',
			volumes: [
				{
					volume_id: 'vol-1',
					name: 'root-volume',
					size: '20 GiB',
					device_name: 'vda',
					read_only: false,
					health: 'healthy'
				}
			],
			mediaAttachments: [],
			bootOrder: [],
			mediaBootGate: gate(),
			desiredGeneration: 7,
			...props
		}
	});
}

describe('VmIsoMediaSection', () => {
	beforeEach(() => {
		for (const fn of [attachVmIsoMedia, detachVmIsoMedia, updateVmBootOrder]) {
			vi.mocked(fn).mockReset();
		}
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	it('disables controls with truthful capability, stopped, and direct-kernel reasons', async () => {
		renderSection({ mediaBootGate: gate({ stopped: false }) });
		const mediaSection = screen
			.getByRole('heading', { name: 'ISO media (read-only disk)' })
			.closest('section')!;
		const bootSection = screen.getByRole('heading', { name: 'Boot order' }).closest('section')!;
		expect(within(mediaSection).getByTestId('iso-media-attach').getAttribute('aria-disabled')).toBe(
			'true'
		);
		expect(within(mediaSection).getByTestId('iso-media-disabled-reason').textContent).toContain(
			'Stop the instance'
		);
		expect(within(bootSection).getByTestId('boot-order-edit').getAttribute('aria-disabled')).toBe(
			'true'
		);
		expect(within(bootSection).getByTestId('boot-order-disabled-reason').textContent).toContain(
			'Stop the instance'
		);
		await fireEvent.click(within(mediaSection).getByTestId('iso-media-attach'));
		expect(screen.queryByRole('dialog')).toBeNull();

		cleanup();
		renderSection({ mediaBootGate: gate({ boot_order_ordering_capability: false }) });
		expect(screen.getByTestId('iso-media-attach').getAttribute('aria-disabled')).toBeNull();
		expect(screen.getByTestId('boot-order-disabled-reason').textContent).toContain(
			'capability is not advertised'
		);

		cleanup();
		renderSection({
			mediaBootGate: gate({
				boot_mode: 'direct_kernel',
				firmware_boot: false,
				direct_kernel_boot: true,
				boot_order_supported: false
			})
		});
		expect(screen.getByTestId('iso-media-attach').getAttribute('aria-disabled')).toBeNull();
		expect(screen.getByTestId('boot-order-edit').getAttribute('aria-disabled')).toBe('true');
		expect(screen.getByTestId('boot-order-disabled-reason').textContent).toContain(
			'direct-kernel boot'
		);
	});

	it('attaches approved ISO media through mutateWithRefresh and closes on acceptance', async () => {
		vi.mocked(attachVmIsoMedia).mockResolvedValue(accepted());
		renderSection();

		expect(screen.getByTestId('iso-media-next-boot-note').textContent).toContain('next boot');
		expect(screen.getByTestId('boot-order-feature-label').textContent).toBe(
			'Next boot, firmware-dependent'
		);

		await fireEvent.click(screen.getByTestId('iso-media-attach'));
		const dialog = await screen.findByRole('dialog', {
			name: 'Attach ISO media (read-only disk)'
		});
		await fireEvent.input(within(dialog).getByTestId('iso-media-source-input'), {
			target: { value: ` ${MEDIA_PATH} ` }
		});
		await fireEvent.input(within(dialog).getByTestId('iso-media-attachment-id-input'), {
			target: { value: ' media-a ' }
		});
		expect(within(dialog).getByTestId('iso-media-read-only-note').textContent).toContain(
			'always attached as a read-only raw disk'
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach ISO media' }));

		await waitFor(() =>
			expect(attachVmIsoMedia).toHaveBeenCalledWith(
				{
					vm_id: 'vm-1',
					source_path: MEDIA_PATH,
					attachment_id: 'media-a',
					read_only: true,
					expected_generation: 7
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

	it('refuses invalid source paths locally without sending a request', async () => {
		renderSection();
		await fireEvent.click(screen.getByTestId('iso-media-attach'));
		const dialog = await screen.findByRole('dialog', {
			name: 'Attach ISO media (read-only disk)'
		});
		await fireEvent.input(within(dialog).getByTestId('iso-media-source-input'), {
			target: { value: '/srv/media/../etc/passwd' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach ISO media' }));
		const error = await within(dialog).findByTestId('iso-media-attach-error');
		expect(error.textContent).toContain('..');
		expect(attachVmIsoMedia).not.toHaveBeenCalled();
	});

	it('detaches ISO media with truthful non-deletion copy and blocks referenced media', async () => {
		vi.mocked(detachVmIsoMedia).mockResolvedValue(accepted('task-media-2'));
		renderSection({
			mediaAttachments: [mediaAttachment()],
			bootOrder: ['media-a']
		});
		const mediaSection = screen
			.getByRole('heading', { name: 'ISO media (read-only disk)' })
			.closest('section')!;
		const detach = within(mediaSection).getByTestId('iso-media-detach-media-a');
		expect(detach.getAttribute('aria-disabled')).toBe('true');
		expect(detach.getAttribute('title')).toContain('boot order');
		await fireEvent.click(detach);
		expect(screen.queryByRole('dialog')).toBeNull();

		cleanup();
		renderSection({ mediaAttachments: [mediaAttachment()] });
		await fireEvent.click(screen.getByTestId('iso-media-detach-media-a'));
		const dialog = await screen.findByRole('dialog', {
			name: 'Detach ISO media (read-only disk)'
		});
		expect(within(dialog).getByTestId('iso-media-detach-note').textContent).toContain(
			'does not delete the host file'
		);
		expect(within(dialog).queryByText(/CD-ROM|ATAPI|eject/i)).toBeNull();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Detach' }));
		await waitFor(() =>
			expect(detachVmIsoMedia).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', attachment_id: 'media-a', expected_generation: 7 },
				'test-token'
			)
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('edits and clears boot order through mutateWithRefresh', async () => {
		vi.mocked(updateVmBootOrder).mockResolvedValue({
			...accepted('task-boot-1'),
			ordered_attachment_ids: ['vol-1', 'media-a'],
			boot_order: ['vol-1', 'media-a'],
			firmware_dependent: true
		});
		renderSection({ mediaAttachments: [mediaAttachment()], bootOrder: ['media-a'] });

		expect(screen.getByTestId('boot-order-next-boot-note').textContent).toContain(
			'firmware-dependent'
		);
		await fireEvent.click(screen.getByTestId('boot-order-edit'));
		const dialog = await screen.findByRole('dialog', { name: 'Edit boot order' });
		await fireEvent.click(within(dialog).getByTestId('boot-order-toggle-vol-1'));
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Move vol-1 up' }));
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save boot order' }));
		await waitFor(() =>
			expect(updateVmBootOrder).toHaveBeenCalledWith(
				{
					vm_id: 'vm-1',
					ordered_attachment_ids: ['vol-1', 'media-a'],
					expected_generation: 7
				},
				'test-token'
			)
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

		await fireEvent.click(screen.getByTestId('boot-order-edit'));
		const clearDialog = await screen.findByRole('dialog', { name: 'Edit boot order' });
		for (const id of ['vol-1', 'media-a']) {
			const toggle = within(clearDialog).getByTestId(`boot-order-toggle-${id}`) as HTMLInputElement;
			if (toggle.checked) await fireEvent.click(toggle);
		}
		await fireEvent.click(within(clearDialog).getByRole('button', { name: 'Clear boot order' }));
		await waitFor(() =>
			expect(updateVmBootOrder).toHaveBeenLastCalledWith(
				{ vm_id: 'vm-1', ordered_attachment_ids: [], expected_generation: 7 },
				'test-token'
			)
		);
	});
});
