import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/volumes.ts', () => ({
	createVolume: vi.fn(),
	deleteVolume: vi.fn(),
	getVolume: vi.fn(),
	listVolumes: vi.fn(),
	mutateVolume: vi.fn()
}));

vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));

import { BFFError } from '#lib/bff/client.ts';
import { getTask } from '#lib/bff/tasks.ts';
import {
	createVolume,
	deleteVolume,
	getVolume,
	listVolumes,
	mutateVolume
} from '#lib/bff/volumes.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import {
	DISK_SERIAL_GUEST_NOTE,
	GUEST_FILESYSTEM_GROWTH_NOTE,
	ONLINE_RESIZE_ACCEPTED_PENDING_NOTE,
	ONLINE_RESIZE_DEVICE_GROWTH_NOTE,
	ONLINE_RESIZE_PENDING_MARKER_REASON,
	RESIZE_ACCEPTED_PENDING_NOTE
} from '#lib/webui/vm-disks.ts';
import VmDisksSection from './VmDisksSection.svelte';

const ATTACHED = [
	{
		volume_id: 'vol-1',
		name: 'root-volume',
		size: '20 GiB',
		device_name: 'vda',
		serial: 'chv0123456789abcde',
		read_only: false,
		health: 'healthy'
	}
];

function renderSection(props: Record<string, unknown> = {}) {
	return render(VmDisksSection, {
		props: {
			vmId: 'vm-1',
			vmName: 'web-server',
			nodeId: 'node-1',
			volumes: ATTACHED,
			...props
		}
	});
}

function createdResponse() {
	return {
		accepted: true,
		task_id: 'task-create-1',
		volume_id: 'vol-new',
		summary: "Creating volume 'data-disk'",
		next_refresh_path: '/api/v1/tasks/task-create-1'
	};
}

function attachedResponse() {
	return {
		accepted: true,
		task_id: 'task-attach-1',
		volume_id: 'vol-new',
		summary: 'Attaching volume vol-new'
	};
}

describe('VmDisksSection', () => {
	beforeEach(() => {
		for (const fn of [createVolume, deleteVolume, getVolume, listVolumes, mutateVolume, getTask]) {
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

	it('lists attached volumes, links their pages, and fails resize closed when capability evidence is absent', () => {
		renderSection({ desiredPowerState: 'Stopped', observedPowerState: 'Stopped' });

		const section = screen.getByRole('heading', { name: 'Disks' }).closest('section')!;
		expect(within(section).getByRole('link', { name: 'root-volume' }).getAttribute('href')).toBe(
			'/volumes/vol-1'
		);
		const reason = within(section).getByTestId('disk-resize-reason');
		expect(reason.id).not.toBe('');
		expect(reason.textContent).toContain("standalone data volumes (volume kind is 'unknown')");
		const resize = within(section).getByTestId('disk-resize-vol-1');
		expect(resize.getAttribute('aria-disabled')).toBe('true');
		expect(resize.getAttribute('aria-describedby')).toBe(reason.id);
		expect(resize.getAttribute('title')).toContain("volume kind is 'unknown'");
		expect(
			within(section).getByRole('link', { name: 'Volume page for root-volume' }).getAttribute('href')
		).toBe('/volumes/vol-1');
		expect(within(section).getByTestId('disk-resize-guest-note').textContent).toContain(
			GUEST_FILESYSTEM_GROWTH_NOTE
		);
		const serial = within(section).getByTestId('disk-serial-vol-1');
		expect(serial.textContent).toContain('chv0123456789abcde');
		expect(serial.textContent).toContain('/dev/disk/by-id/virtio-chv0123456789abcde');
		expect(within(section).getByTestId('disk-serial-guest-note').textContent).toContain(
			DISK_SERIAL_GUEST_NOTE
		);
	});

	it('enables resize for a stopped attached local raw data volume and submits through mutateWithRefresh', async () => {
		vi.mocked(mutateVolume).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-resize-disk',
			volume_id: 'vol-cap',
			summary: 'Resizing volume data-disk'
		});
		renderSection({
			desiredPowerState: 'Stopped',
			observedPowerState: 'Stopped',
			volumes: [
				{
					volume_id: 'vol-cap',
					name: 'data-disk',
					size: '20.0 GiB',
					capacity_bytes: 20 * 1024 ** 3,
					device_name: 'vdb',
					read_only: false,
					health: 'healthy',
					desired_generation: 4,
					volume_kind: 'data',
					storage_class: 'local',
					image_type: 'raw',
					owner_id: 'u-operator',
					export_ref: ''
				}
			]
		});

		const resize = screen.getByTestId('disk-resize-vol-cap');
		expect(resize.getAttribute('aria-disabled')).toBeNull();
		expect(screen.queryByTestId('disk-resize-reason')).toBeNull();
		await fireEvent.click(resize);
		const dialog = await screen.findByRole('dialog', { name: 'Resize disk' });
		expect(within(dialog).getByTestId('disk-resize-guest-note').textContent).toContain(
			GUEST_FILESYSTEM_GROWTH_NOTE
		);
		const size = within(dialog).getByLabelText(/New size \(GiB\)/) as HTMLInputElement;
		expect(size.value).toBe('20');
		await fireEvent.input(size, { target: { value: '30' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Resize' }));

		await waitFor(() =>
			expect(mutateVolume).toHaveBeenCalledWith(
				{
					volume_id: 'vol-cap',
					action: 'resize',
					force: false,
					resize_bytes: 30 * 1024 ** 3,
					expected_generation: 4
				},
				'test-token'
			)
		);
		await waitFor(() =>
			expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith({
				patterns: ['volumes:', 'vms:'],
				sidebar: true,
				detailId: 'vm-1',
				delayMs: undefined
			})
		);
		expect(operationOutcomes.byOperationId('task-resize-disk')?.message).toContain(
			RESIZE_ACCEPTED_PENDING_NOTE
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('keeps resize disabled for a running instance with a truthful reason and hides online resize without durable capability', async () => {
		renderSection({
			desiredPowerState: 'Running',
			observedPowerState: 'Running',
			volumes: [
				{
					volume_id: 'vol-cap',
					name: 'data-disk',
					size: '20.0 GiB',
					capacity_bytes: 20 * 1024 ** 3,
					device_name: 'vdb',
					read_only: false,
					health: 'healthy',
					desired_generation: 4,
					volume_kind: 'data',
					storage_class: 'local',
					image_type: 'raw',
					owner_id: 'u-operator',
					export_ref: ''
				}
			]
		});

		const reason = screen.getByTestId('disk-resize-reason');
		expect(reason.textContent).toContain('Stop the instance before resizing an attached disk');
		const resize = screen.getByTestId('disk-resize-vol-cap');
		expect(resize.getAttribute('aria-disabled')).toBe('true');
		expect(resize.getAttribute('aria-describedby')).toBe(reason.id);
		await fireEvent.click(resize);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(screen.queryByTestId('disk-online-resize-vol-cap')).toBeNull();
		expect(mutateVolume).not.toHaveBeenCalled();
	});

	it('offers capability-gated online resize for a running VM and submits explicit online intent', async () => {
		vi.mocked(mutateVolume).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-online-resize',
			volume_id: 'vol-online',
			summary: 'Resizing volume online'
		});
		renderSection({
			desiredPowerState: 'Running',
			observedPowerState: 'Running',
			volumes: [
				{
					volume_id: 'vol-online',
					name: 'data-disk',
					size: '20.0 GiB',
					capacity_bytes: 20 * 1024 ** 3,
					device_name: 'vdb',
					read_only: false,
					health: 'healthy',
					desired_generation: 4,
					volume_kind: 'data',
					storage_class: 'local',
					image_type: 'raw',
					owner_id: 'u-operator',
					export_ref: '',
					attachment_id: 'disk-online-1',
					online_resize_gate: {
						capability: true,
						capability_name: 'online-volume-resize',
						authority_mode: 'core-managed',
						core_managed_authority: true,
						scope_eligible: true,
						vm_running: true,
						pending_resize: false,
						supported: true,
						refusal_reason: null
					}
				}
			]
		});

		const online = screen.getByTestId('disk-online-resize-vol-online');
		expect(online.getAttribute('aria-disabled')).toBeNull();
		await fireEvent.click(online);
		const dialog = await screen.findByRole('dialog', { name: 'Resize disk online' });
		expect(within(dialog).getByTestId('disk-online-resize-note').textContent).toContain(
			ONLINE_RESIZE_DEVICE_GROWTH_NOTE
		);
		expect(within(dialog).queryByTestId('disk-resize-guest-note')).toBeNull();
		await fireEvent.input(within(dialog).getByLabelText(/New size \(GiB\)/), {
			target: { value: '30' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Resize' }));

		await waitFor(() =>
			expect(mutateVolume).toHaveBeenCalledWith(
				{
					volume_id: 'vol-online',
					action: 'resize',
					force: false,
					resize_bytes: 30 * 1024 ** 3,
					expected_generation: 4,
					online: true,
					attachment_id: 'disk-online-1'
				},
				'test-token'
			)
		);
		expect(operationOutcomes.byOperationId('task-online-resize')?.message).toContain(
			ONLINE_RESIZE_ACCEPTED_PENDING_NOTE
		);
		expect(operationOutcomes.byOperationId('task-online-resize')?.message).not.toContain(
			RESIZE_ACCEPTED_PENDING_NOTE
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('shows online resize unavailable when the capability is advertised but pending or ineligible', async () => {
		renderSection({
			desiredPowerState: 'Running',
			observedPowerState: 'Running',
			volumes: [
				{
					volume_id: 'vol-pending',
					name: 'data-disk',
					size: '20.0 GiB',
					capacity_bytes: 20 * 1024 ** 3,
					device_name: 'vdb',
					read_only: false,
					health: 'healthy',
					desired_generation: 4,
					volume_kind: 'data',
					storage_class: 'local',
					image_type: 'raw',
					owner_id: 'u-operator',
					export_ref: '',
					attachment_id: 'disk-online-1',
					resize_operation_id: 'op-online-resize',
					resize_to_bytes: 30 * 1024 ** 3,
					online_resize_gate: {
						capability: true,
						capability_name: 'online-volume-resize',
						authority_mode: 'core-managed',
						core_managed_authority: true,
						scope_eligible: false,
						vm_running: true,
						pending_resize: true,
						supported: false,
						refusal_reason: 'volume vol-pending already has an in-flight resize operation'
					}
				}
			]
		});

		const reason = screen.getByTestId('disk-online-resize-reason');
		expect(reason.textContent).toContain(ONLINE_RESIZE_PENDING_MARKER_REASON);
		const online = screen.getByTestId('disk-online-resize-vol-pending');
		expect(online.getAttribute('aria-disabled')).toBe('true');
		expect(online.getAttribute('aria-describedby')).toBe(reason.id);
		await fireEvent.click(online);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(mutateVolume).not.toHaveBeenCalled();
	});

	it('preserves a backend resize refusal verbatim without closing the dialog', async () => {
		vi.mocked(mutateVolume).mockRejectedValueOnce(
			new BFFError("volume data-disk is attached to vm-1; stop it first", 409, 'CONFLICT')
		);
		renderSection({
			desiredPowerState: 'Stopped',
			observedPowerState: 'Stopped',
			volumes: [
				{
					volume_id: 'vol-cap',
					name: 'data-disk',
					size: '20.0 GiB',
					capacity_bytes: 20 * 1024 ** 3,
					device_name: 'vdb',
					read_only: false,
					health: 'healthy',
					desired_generation: 4,
					volume_kind: 'data',
					storage_class: 'local',
					image_type: 'raw',
					owner_id: 'u-operator',
					export_ref: ''
				}
			]
		});

		await fireEvent.click(screen.getByTestId('disk-resize-vol-cap'));
		const dialog = await screen.findByRole('dialog', { name: 'Resize disk' });
		await fireEvent.input(within(dialog).getByLabelText(/New size \(GiB\)/), {
			target: { value: '30' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Resize' }));
		const error = await within(dialog).findByTestId('disk-resize-error');
		expect(error.textContent).toBe('volume data-disk is attached to vm-1; stop it first');
		expect(screen.getByRole('dialog', { name: 'Resize disk' })).toBeTruthy();
	});


	it('validates growth-only size locally before calling mutateVolume', async () => {
		vi.mocked(mutateVolume).mockResolvedValue({
			accepted: true,
			task_id: 'task-resize-disk',
			volume_id: 'vol-cap',
			summary: 'Resizing volume data-disk'
		});
		renderSection({
			desiredPowerState: 'Stopped',
			observedPowerState: 'Stopped',
			volumes: [
				{
					volume_id: 'vol-cap',
					name: 'data-disk',
					size: '20.0 GiB',
					capacity_bytes: 20 * 1024 ** 3,
					device_name: 'vdb',
					read_only: false,
					health: 'healthy',
					desired_generation: 4,
					volume_kind: 'data',
					storage_class: 'local',
					image_type: 'raw',
					owner_id: 'u-operator',
					export_ref: ''
				}
			]
		});

		await fireEvent.click(screen.getByTestId('disk-resize-vol-cap'));
		const dialog = await screen.findByRole('dialog', { name: 'Resize disk' });
		await fireEvent.input(within(dialog).getByLabelText(/New size \(GiB\)/), {
			target: { value: '20' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Resize' }));
		expect(await within(dialog).findByText('New size must be larger than current size')).toBeTruthy();
		expect(mutateVolume).not.toHaveBeenCalled();
	});

	it('adds a disk by creating then attaching as two tracked operations', async () => {
		vi.mocked(createVolume).mockResolvedValue(createdResponse());
		vi.mocked(mutateVolume).mockResolvedValue(attachedResponse());
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		const node = within(dialog).getByLabelText(/Placement node/) as HTMLInputElement;
		expect(node.value).toBe('node-1');
		expect(node.readOnly).toBe(true);

		await fireEvent.input(within(dialog).getByLabelText(/Name/), {
			target: { value: 'data-disk' }
		});
		await fireEvent.input(within(dialog).getByLabelText(/Size \(GiB\)/), {
			target: { value: '20' }
		});
		await fireEvent.change(within(dialog).getByLabelText(/Storage class/), {
			target: { value: 'local' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		await waitFor(() =>
			expect(createVolume).toHaveBeenCalledWith(
				{
					name: 'data-disk',
					node_id: 'node-1',
					capacity_bytes: 20 * 1024 ** 3,
					storage_class: 'local'
				},
				'test-token'
			)
		);
		await waitFor(() =>
			expect(mutateVolume).toHaveBeenCalledWith(
				{ volume_id: 'vol-new', action: 'attach', force: false, vm_id: 'vm-1' },
				'test-token'
			)
		);
		expect(vi.mocked(createVolume).mock.invocationCallOrder[0]).toBeLessThan(
			vi.mocked(mutateVolume).mock.invocationCallOrder[0]
		);
		await waitFor(() =>
			expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith({
				patterns: ['volumes:', 'vms:'],
				sidebar: true,
				detailId: 'vm-1',
				delayMs: undefined
			})
		);
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledTimes(2);
		expect(operationOutcomes.byOperationId('task-create-1')?.phase).toBe('accepted-running');
		expect(operationOutcomes.byOperationId('task-attach-1')?.phase).toBe('accepted-running');
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('fails closed when the instance has no placement node', async () => {
		renderSection({ nodeId: '' });
		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });

		expect(within(dialog).getByText('Instance host placement is unavailable.')).toBeTruthy();
		const submit = within(dialog).getByRole('button', { name: 'Add disk' }) as HTMLButtonElement;
		expect(submit.disabled).toBe(true);
		await fireEvent.click(submit);
		expect(createVolume).not.toHaveBeenCalled();
		expect(mutateVolume).not.toHaveBeenCalled();
	});

	it('reports a created-but-unattached volume and retries attach without recreating', async () => {
		vi.mocked(createVolume).mockResolvedValue(createdResponse());
		vi.mocked(mutateVolume)
			.mockRejectedValueOnce(new BFFError('volume vol-new is busy on node-1', 409, 'CONFLICT'))
			.mockResolvedValueOnce(attachedResponse());
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.input(within(dialog).getByLabelText(/Name/), {
			target: { value: 'data-disk' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const recovery = await within(dialog).findByTestId('add-disk-recovery');
		expect(recovery.textContent).toContain('was created but not attached');
		expect(recovery.textContent).toContain('volume vol-new is busy on node-1');
		expect(within(dialog).getByRole('button', { name: 'Attach' })).toBeTruthy();
		expect(within(dialog).getByRole('button', { name: 'Delete volume' })).toBeTruthy();
		expect(deleteVolume).not.toHaveBeenCalled();
		expect(createVolume).toHaveBeenCalledTimes(1);
		expect(mutateVolume).toHaveBeenCalledTimes(1);

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach' }));
		await waitFor(() => expect(mutateVolume).toHaveBeenCalledTimes(2));
		expect(vi.mocked(mutateVolume).mock.calls[1][0]).toEqual({
			volume_id: 'vol-new',
			action: 'attach',
			force: false,
			vm_id: 'vm-1'
		});
		expect(createVolume).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('deletes a created-but-unattached volume only when the operator explicitly asks', async () => {
		vi.mocked(createVolume).mockResolvedValue(createdResponse());
		vi.mocked(mutateVolume).mockRejectedValueOnce(new BFFError('attach refused', 409, 'CONFLICT'));
		vi.mocked(getVolume).mockResolvedValue({
			summary: { volume_id: 'vol-new', desired_generation: 3 }
		} as never);
		vi.mocked(deleteVolume).mockResolvedValue({
			accepted: true,
			task_id: 'task-delete-1',
			volume_id: 'vol-new',
			summary: 'Deleting volume vol-new',
			next_refresh_path: '/api/v1/tasks/task-delete-1'
		});
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));
		await within(dialog).findByTestId('add-disk-recovery');
		expect(deleteVolume).not.toHaveBeenCalled();

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete volume' }));
		await waitFor(() =>
			expect(getVolume).toHaveBeenCalledWith({ volume_id: 'vol-new' }, 'test-token')
		);
		await waitFor(() =>
			expect(deleteVolume).toHaveBeenCalledWith(
				{ volume_id: 'vol-new', expected_generation: 3 },
				'test-token'
			)
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('attaches an existing unattached volume on the same node with the attach contract', async () => {
		vi.mocked(listVolumes).mockResolvedValue({
			items: [
				{
					volume_id: 'vol-free',
					name: 'scratch',
					node_id: 'node-1',
					health: 'healthy',
					size: '10 GiB',
					attached_vm_id: '',
					attached_vm_name: '',
					status: 'Available',
					last_task: ''
				},
				{
					volume_id: 'vol-other-node',
					name: 'elsewhere',
					node_id: 'node-2',
					health: 'healthy',
					size: '10 GiB',
					attached_vm_id: '',
					attached_vm_name: '',
					status: 'Available',
					last_task: ''
				},
				{
					volume_id: 'vol-busy',
					name: 'busy',
					node_id: 'node-1',
					health: 'healthy',
					size: '10 GiB',
					attached_vm_id: 'vm-2',
					attached_vm_name: 'other-vm',
					status: 'Attached',
					last_task: ''
				}
			],
			page: { page: 1, page_size: 200, total_items: 3 },
			filters: { applied: {} }
		});
		vi.mocked(mutateVolume).mockResolvedValue({
			accepted: true,
			task_id: 'task-attach-existing',
			volume_id: 'vol-free',
			summary: 'Attaching volume vol-free'
		});
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-attach-existing'));
		const dialog = await screen.findByRole('dialog', { name: 'Attach existing disk' });
		await waitFor(() =>
			expect(listVolumes).toHaveBeenCalledWith(
				{ page: 1, page_size: 200, filters: {} },
				'test-token'
			)
		);
		const select = (await within(dialog).findByLabelText(/Volume/)) as HTMLSelectElement;
		const values = Array.from(select.options).map((option) => option.value);
		expect(values).toEqual(['', 'vol-free']);
		await fireEvent.change(select, { target: { value: 'vol-free' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach' }));

		await waitFor(() =>
			expect(mutateVolume).toHaveBeenCalledWith(
				{ volume_id: 'vol-free', action: 'attach', force: false, vm_id: 'vm-1' },
				'test-token'
			)
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('detaches with action detach + vm_id and preserves the backend refusal verbatim', async () => {
		const refusal =
			'volume root-volume is still mounted by the guest; unmount it before detaching';
		vi.mocked(mutateVolume)
			.mockRejectedValueOnce(new BFFError(refusal, 409, 'CONFLICT'))
			.mockResolvedValueOnce({
				accepted: true,
				task_id: 'task-detach-1',
				volume_id: 'vol-1',
				summary: 'Detaching volume root-volume'
			});
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-detach-vol-1'));
		const dialog = await screen.findByRole('dialog', { name: 'Detach disk' });
		expect(dialog.textContent).toContain('root-volume');
		expect(within(dialog).getByTestId('detach-disk-warning').textContent).toContain(
			'The guest must not be using this volume'
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Detach' }));

		await waitFor(() =>
			expect(mutateVolume).toHaveBeenCalledWith(
				{ volume_id: 'vol-1', action: 'detach', force: false, vm_id: 'vm-1' },
				'test-token'
			)
		);
		const error = await within(dialog).findByTestId('detach-disk-error');
		expect(error.textContent).toBe(refusal);
		expect(screen.getByRole('dialog', { name: 'Detach disk' })).toBeTruthy();

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Detach' }));
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('clears submitting after create rejection, re-enables Cancel/Add disk, and shows the inline error', async () => {
		vi.mocked(createVolume).mockRejectedValueOnce(
			new BFFError('volume name already exists on node-1', 409, 'CONFLICT')
		);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const error = await within(dialog).findByTestId('add-disk-error');
		expect(error.textContent).toContain('volume name already exists on node-1');
		const add = within(dialog).getByRole('button', { name: 'Add disk' }) as HTMLButtonElement;
		const cancel = within(dialog).getByRole('button', { name: 'Cancel' }) as HTMLButtonElement;
		expect(add.disabled).toBe(false);
		expect(cancel.disabled).toBe(false);
		expect(mutateVolume).not.toHaveBeenCalled();

		await fireEvent.click(cancel);
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('surfaces a rejected create operation response inline without leaving submitting stuck', async () => {
		vi.mocked(createVolume).mockResolvedValueOnce({
			accepted: false,
			error_code: 'QUOTA_EXCEEDED',
			error_message: 'volume quota exceeded',
			summary: 'Volume quota exceeded'
		} as never);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const error = await within(dialog).findByTestId('add-disk-error');
		expect(error.textContent).toContain('volume quota exceeded');
		expect(error.textContent).not.toBe('Failed to create volume');
		const add = within(dialog).getByRole('button', { name: 'Add disk' }) as HTMLButtonElement;
		expect(add.disabled).toBe(false);
		expect(mutateVolume).not.toHaveBeenCalled();
		expect(operationOutcomes.entries.some((entry) => entry.errorCode === 'QUOTA_EXCEEDED')).toBe(
			true
		);
	});

	it('validates add-disk fields locally before calling create', async () => {
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.input(within(dialog).getByLabelText(/Name/), { target: { value: '' } });
		await fireEvent.input(within(dialog).getByLabelText(/Size \(GiB\)/), { target: { value: '0' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		expect(await within(dialog).findByText('Name is required')).toBeTruthy();
		expect(
			within(dialog).getByText('Size must be between 1 and 65536 GiB (64 TiB)')
		).toBeTruthy();
		expect(createVolume).not.toHaveBeenCalled();
		expect(mutateVolume).not.toHaveBeenCalled();
		expect(
			(within(dialog).getByRole('button', { name: 'Add disk' }) as HTMLButtonElement).disabled
		).toBe(false);
	});

	it('locks the add-disk create form on an ambiguous timeout instead of allowing blind resubmission', async () => {
		vi.mocked(createVolume).mockRejectedValueOnce(new BFFError('Request timed out', 0, 'TIMEOUT'));
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('ambiguous');
		expect(notice.textContent).toContain('Request timed out');
		expect(notice.textContent).toContain('No success or failure is confirmed');
		expect(within(dialog).queryByRole('button', { name: 'Add disk' })).toBeNull();
		expect(within(dialog).queryByLabelText(/Name/)).toBeNull();
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(mutateVolume).not.toHaveBeenCalled();
		expect(operationOutcomes.entries.some((entry) => entry.phase === 'ambiguous')).toBe(true);

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Close' }));
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('keeps create locked when an accepted response omits volume_id', async () => {
		vi.mocked(createVolume).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-create-idless',
			volume_id: '',
			summary: 'Creating volume idless-disk',
			next_refresh_path: '/api/v1/tasks/task-create-idless'
		});
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const blocked = await within(dialog).findByTestId('add-disk-outcome');
		expect(blocked.textContent).toContain('did not include a volume ID');
		expect(blocked.textContent).toContain('task-create-idless');
		expect(blocked.textContent).toContain('Do not submit another create');
		expect(within(dialog).queryByRole('button', { name: 'Add disk' })).toBeNull();
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(createVolume).toHaveBeenCalledTimes(1);
		expect(mutateVolume).not.toHaveBeenCalled();
	});

	it('keeps a refresh-unknown outcome notice when create state refresh fails', async () => {
		vi.mocked(createVolume).mockResolvedValueOnce(createdResponse());
		vi.mocked(liveState.invalidateAndRefresh).mockRejectedValueOnce(new Error('inventory 503'));
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('refresh-unknown');
		expect(notice.textContent).toContain('inventory 503');
		expect(within(dialog).getByTestId('operation-refresh')).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Add disk' })).toBeNull();
		expect(mutateVolume).not.toHaveBeenCalled();
		expect(operationOutcomes.entries.some((entry) => entry.phase === 'refresh-unknown')).toBe(
			true
		);
	});

	it('distinguishes an ambiguous attach outcome and suppresses blind Attach retry', async () => {
		vi.mocked(createVolume).mockResolvedValueOnce(createdResponse());
		vi.mocked(mutateVolume).mockRejectedValueOnce(
			new BFFError('Request timed out', 0, 'TIMEOUT')
		);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const recovery = await within(dialog).findByTestId('add-disk-recovery');
		expect(recovery.getAttribute('data-mode')).toBe('unknown');
		expect(recovery.textContent).toContain('(vol-new) was created; attach outcome unknown');
		expect(recovery.textContent).toContain('reconcile before retrying.');
		expect(
			within(recovery).getByTestId('operation-outcome').getAttribute('data-phase')
		).toBe('ambiguous');
		expect(within(dialog).queryByRole('button', { name: 'Attach' })).toBeNull();
		expect(within(dialog).getByRole('button', { name: 'Delete volume' })).toBeTruthy();
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(createVolume).toHaveBeenCalledTimes(1);
		expect(mutateVolume).toHaveBeenCalledTimes(1);
	});

	it('keeps the created volume recovery distinct when attach state refresh is unknown', async () => {
		vi.mocked(createVolume).mockResolvedValueOnce(createdResponse());
		vi.mocked(mutateVolume).mockResolvedValueOnce(attachedResponse());
		vi.mocked(liveState.invalidateAndRefresh)
			.mockReset()
			.mockResolvedValueOnce(undefined)
			.mockRejectedValueOnce(new Error('inventory 503'));
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const recovery = await within(dialog).findByTestId('add-disk-recovery');
		expect(recovery.getAttribute('data-mode')).toBe('unknown');
		expect(recovery.textContent).toContain('attach outcome unknown — reconcile before retrying.');
		expect(
			within(recovery).getByTestId('operation-outcome').getAttribute('data-phase')
		).toBe('refresh-unknown');
		expect(within(recovery).getByTestId('operation-refresh')).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Attach' })).toBeNull();
		expect(within(dialog).getByRole('button', { name: 'Delete volume' })).toBeTruthy();
		expect(mutateVolume).toHaveBeenCalledTimes(1);
	});

	it.each([
		{ startPhase: 'refresh-unknown', targetStatus: 'Succeeded', expectedMode: 'success' },
		{ startPhase: 'refresh-unknown', targetStatus: 'Failed', expectedMode: 'failed' },
		{ startPhase: 'ambiguous', targetStatus: 'Succeeded', expectedMode: 'success' },
		{ startPhase: 'ambiguous', targetStatus: 'Failed', expectedMode: 'failed' }
	] as const)(
		'reconciles $startPhase attach recovery to $targetStatus with $expectedMode copy and actions',
		async ({ startPhase, targetStatus, expectedMode }) => {
			vi.mocked(createVolume).mockResolvedValueOnce(createdResponse());
			vi.mocked(mutateVolume).mockResolvedValueOnce(attachedResponse());
			vi.mocked(liveState.invalidateAndRefresh)
				.mockReset()
				.mockResolvedValueOnce(undefined)
				.mockRejectedValueOnce(new Error('inventory 503'));
			renderSection();

			await fireEvent.click(screen.getByTestId('disk-add'));
			const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
			await fireEvent.input(within(dialog).getByLabelText(/Name/), {
				target: { value: 'data-disk' }
			});
			await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

			const recovery = await within(dialog).findByTestId('add-disk-recovery');
			expect(recovery.getAttribute('data-mode')).toBe('unknown');
			expect(
				within(recovery).getByTestId('operation-outcome').getAttribute('data-phase')
			).toBe('refresh-unknown');
			if (startPhase === 'ambiguous') {
				const entry = operationOutcomes.byOperationId('task-attach-1')!;
				operationOutcomes.recordAmbiguous(
					{
						action: 'AttachVolume',
						actionLabel: 'Attach disk',
						targetKind: 'volume',
						targetId: 'vol-new',
						targetLabel: 'data-disk'
					},
					'Request timed out',
					entry.key,
					undefined,
					{ errorCode: 'TIMEOUT', errorMessage: 'Request timed out' }
				);
				await waitFor(() =>
					expect(
						within(recovery).getByTestId('operation-outcome').getAttribute('data-phase')
					).toBe('ambiguous')
				);
				expect(recovery.getAttribute('data-mode')).toBe('unknown');
				expect(within(dialog).queryByRole('button', { name: 'Attach' })).toBeNull();
			}
			vi.mocked(getTask).mockResolvedValueOnce({
				detail: {
					task_id: 'task-attach-1',
					status: targetStatus,
					operation: 'AttachVolume',
					resource_kind: 'volume',
					resource_id: 'vol-new',
					actor: 'webui',
					started_unix_ms: 1,
					finished_unix_ms: 2,
					...(targetStatus === 'Failed'
						? { error_code: 'ATTACH_FAILED', error_message: 'device is busy' }
						: {})
				}
			} as never);

			await fireEvent.click(within(recovery).getByTestId('operation-reconcile'));
			const terminalPhase =
				targetStatus === 'Succeeded' ? 'terminal-success' : 'terminal-failure';
			await waitFor(() =>
				expect(
					within(recovery).getByTestId('operation-outcome').getAttribute('data-phase')
				).toBe(terminalPhase)
			);
			await waitFor(() => expect(recovery.getAttribute('data-mode')).toBe(expectedMode));

			if (expectedMode === 'success') {
				expect(recovery.textContent).toContain(
					'Volume "data-disk" (vol-new) was created and attached.'
				);
				expect(recovery.textContent).toContain('no recovery action is needed');
				expect(within(dialog).queryByRole('button', { name: 'Attach' })).toBeNull();
				expect(within(dialog).queryByRole('button', { name: 'Delete volume' })).toBeNull();
				expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
			} else {
				expect(recovery.textContent).toContain(
					'Volume "data-disk" (vol-new) was created, but the attach task failed'
				);
				expect(within(dialog).getByRole('button', { name: 'Attach' })).toBeTruthy();
				expect(within(dialog).getByRole('button', { name: 'Delete volume' })).toBeTruthy();
				vi.mocked(mutateVolume).mockResolvedValueOnce({
					...attachedResponse(),
					task_id: 'task-attach-1-retry'
				});
				await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach' }));
				await waitFor(() => expect(mutateVolume).toHaveBeenCalledTimes(2));
				await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
			}
		}
	);

	it('offers explicit Attach recovery only for a confirmed terminal attach failure', async () => {
		vi.mocked(createVolume).mockResolvedValueOnce(createdResponse());
		vi.mocked(mutateVolume).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-attach-failed',
			volume_id: 'vol-new',
			summary: 'Attaching volume vol-new',
			recorded_status: 'Failed',
			error_code: 'ATTACH_FAILED',
			error_message: 'device is busy'
		} as never);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-add'));
		const dialog = await screen.findByRole('dialog', { name: 'Add disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add disk' }));

		const recovery = await within(dialog).findByTestId('add-disk-recovery');
		expect(recovery.getAttribute('data-mode')).toBe('failed');
		expect(recovery.textContent).toContain('the attach task failed — review the cause before retrying.');
		expect(
			within(recovery).getByTestId('operation-outcome').getAttribute('data-phase')
		).toBe('terminal-failure');
		expect(within(dialog).getByRole('button', { name: 'Attach' })).toBeTruthy();
		expect(within(dialog).getByRole('button', { name: 'Delete volume' })).toBeTruthy();
	});

	it('paginates attach-existing volume loading through every page', async () => {
		const volumeItem = (volumeId: string) => ({
			volume_id: volumeId,
			name: volumeId,
			node_id: 'node-1',
			health: 'healthy',
			size: '10 GiB',
			attached_vm_id: '',
			attached_vm_name: '',
			status: 'Available',
			last_task: ''
		});
		vi.mocked(listVolumes).mockImplementation(async (req) => ({
			items: req.page === 1 ? [volumeItem('vol-page-1')] : [volumeItem('vol-page-2')],
			page: { page: req.page, page_size: 200, total_items: 2, total_pages: 2 },
			filters: { applied: {} }
		}));
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-attach-existing'));
		const dialog = await screen.findByRole('dialog', { name: 'Attach existing disk' });
		const select = (await within(dialog).findByLabelText(/Volume/)) as HTMLSelectElement;
		expect(Array.from(select.options).map((option) => option.value)).toEqual([
			'',
			'vol-page-1',
			'vol-page-2'
		]);
		expect(listVolumes).toHaveBeenCalledTimes(2);
		expect(listVolumes).toHaveBeenNthCalledWith(
			1,
			{ page: 1, page_size: 200, filters: {} },
			'test-token'
		);
		expect(listVolumes).toHaveBeenNthCalledWith(
			2,
			{ page: 2, page_size: 200, filters: {} },
			'test-token'
		);
	});

	it('shows attach-existing load failure inline and disables Attach', async () => {
		vi.mocked(listVolumes).mockRejectedValueOnce(
			new BFFError('volume inventory unavailable', 503, 'UNAVAILABLE')
		);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-attach-existing'));
		const dialog = await screen.findByRole('dialog', { name: 'Attach existing disk' });
		const error = await within(dialog).findByTestId('attach-disk-error');
		expect(error.textContent).toContain('volume inventory unavailable');
		expect(within(dialog).queryByLabelText(/Volume/)).toBeNull();
		expect(
			(within(dialog).getByRole('button', { name: 'Attach' }) as HTMLButtonElement).disabled
		).toBe(true);
	});

	it('keeps attach-existing form available after a rejected attach and shows the reason inline', async () => {
		vi.mocked(listVolumes).mockResolvedValueOnce({
			items: [
				{
					volume_id: 'vol-free',
					name: 'scratch',
					node_id: 'node-1',
					health: 'healthy',
					size: '10 GiB',
					attached_vm_id: '',
					attached_vm_name: '',
					status: 'Available',
					last_task: ''
				}
			],
			page: { page: 1, page_size: 200, total_items: 1 },
			filters: { applied: {} }
		});
		vi.mocked(mutateVolume).mockRejectedValueOnce(
			new BFFError('volume vol-free is busy on node-1', 409, 'CONFLICT')
		);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-attach-existing'));
		const dialog = await screen.findByRole('dialog', { name: 'Attach existing disk' });
		await fireEvent.change((await within(dialog).findByLabelText(/Volume/)) as HTMLSelectElement, {
			target: { value: 'vol-free' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach' }));

		const error = await within(dialog).findByTestId('attach-disk-error');
		expect(error.textContent).toContain('volume vol-free is busy on node-1');
		expect(within(dialog).getByLabelText(/Volume/)).toBeTruthy();
		expect(
			(within(dialog).getByRole('button', { name: 'Attach' }) as HTMLButtonElement).disabled
		).toBe(false);
		expect(mutateVolume).toHaveBeenCalledTimes(1);
	});

	it('keeps a persistent ambiguous outcome notice for attach-existing timeouts', async () => {
		vi.mocked(listVolumes).mockResolvedValueOnce({
			items: [
				{
					volume_id: 'vol-free',
					name: 'scratch',
					node_id: 'node-1',
					health: 'healthy',
					size: '10 GiB',
					attached_vm_id: '',
					attached_vm_name: '',
					status: 'Available',
					last_task: ''
				}
			],
			page: { page: 1, page_size: 200, total_items: 1 },
			filters: { applied: {} }
		});
		vi.mocked(mutateVolume).mockRejectedValueOnce(
			new BFFError('Request timed out', 0, 'TIMEOUT')
		);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-attach-existing'));
		const dialog = await screen.findByRole('dialog', { name: 'Attach existing disk' });
		await fireEvent.change((await within(dialog).findByLabelText(/Volume/)) as HTMLSelectElement, {
			target: { value: 'vol-free' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach' }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('ambiguous');
		expect(notice.textContent).toContain('Request timed out');
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Attach' })).toBeNull();
		expect(within(dialog).queryByLabelText(/Volume/)).toBeNull();
	});

	it('keeps a persistent refresh-unknown outcome notice for attach-existing state refresh failures', async () => {
		vi.mocked(listVolumes).mockResolvedValueOnce({
			items: [
				{
					volume_id: 'vol-free',
					name: 'scratch',
					node_id: 'node-1',
					health: 'healthy',
					size: '10 GiB',
					attached_vm_id: '',
					attached_vm_name: '',
					status: 'Available',
					last_task: ''
				}
			],
			page: { page: 1, page_size: 200, total_items: 1 },
			filters: { applied: {} }
		});
		vi.mocked(mutateVolume).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-attach-1',
			volume_id: 'vol-free',
			summary: 'Attaching volume vol-free'
		});
		vi.mocked(liveState.invalidateAndRefresh).mockRejectedValueOnce(new Error('inventory 503'));
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-attach-existing'));
		const dialog = await screen.findByRole('dialog', { name: 'Attach existing disk' });
		await fireEvent.change((await within(dialog).findByLabelText(/Volume/)) as HTMLSelectElement, {
			target: { value: 'vol-free' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Attach' }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('refresh-unknown');
		expect(notice.textContent).toContain('displayed state is stale');
		expect(within(dialog).getByTestId('operation-refresh')).toBeTruthy();
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Attach' })).toBeNull();
		expect(within(dialog).queryByLabelText(/Volume/)).toBeNull();
	});

	it('keeps a persistent refresh-unknown outcome notice for detach state refresh failures', async () => {
		vi.mocked(mutateVolume).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-detach-1',
			volume_id: 'vol-1',
			summary: 'Detaching volume root-volume'
		});
		vi.mocked(liveState.invalidateAndRefresh).mockRejectedValueOnce(new Error('inventory 503'));
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-detach-vol-1'));
		const dialog = await screen.findByRole('dialog', { name: 'Detach disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Detach' }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('refresh-unknown');
		expect(notice.textContent).toContain('displayed state is stale');
		expect(within(dialog).getByTestId('operation-refresh')).toBeTruthy();
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Detach' })).toBeNull();
	});

	it('keeps a persistent ambiguous outcome notice for detach timeouts', async () => {
		vi.mocked(mutateVolume).mockRejectedValueOnce(
			new BFFError('Request timed out', 0, 'TIMEOUT')
		);
		renderSection();

		await fireEvent.click(screen.getByTestId('disk-detach-vol-1'));
		const dialog = await screen.findByRole('dialog', { name: 'Detach disk' });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Detach' }));

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('ambiguous');
		expect(notice.textContent).toContain('Request timed out');
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Detach' })).toBeNull();
	});
});
