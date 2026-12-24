import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import MaintenanceWindowCreateModal from './MaintenanceWindowCreateModal.svelte';
import { createMaintenanceWindow } from '#lib/bff/maintenance.ts';
import { BFFError } from '#lib/bff/client.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';

vi.mock('#lib/bff/maintenance.ts', () => ({
	createMaintenanceWindow: vi.fn()
}));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));

const HOSTS = [
	{ node_id: 'node-1', name: 'hv-01' },
	{ node_id: 'node-2', name: 'hv-02' }
];

function byId<T extends HTMLElement = HTMLInputElement>(id: string): T {
	const element = document.getElementById(id);
	if (!element) throw new Error(`#${id} is not rendered`);
	return element as T;
}

async function fillForm(values?: {
	reason?: string;
	scope?: string;
	start?: string;
	end?: string;
}) {
	await fireEvent.input(byId('maintenance-reason'), {
		target: { value: values?.reason ?? 'kernel upgrade' }
	});
	await fireEvent.change(byId<HTMLSelectElement>('maintenance-scope'), {
		target: { value: values?.scope ?? 'node-1' }
	});
	await fireEvent.input(byId('maintenance-starts-at'), {
		target: { value: values?.start ?? '2027-01-15T11:00' }
	});
	await fireEvent.input(byId('maintenance-ends-at'), {
		target: { value: values?.end ?? '2027-01-15T12:00' }
	});
}

async function submit() {
	await fireEvent.submit(byId<HTMLFormElement>('create-maintenance-window-form'));
}

const CREATED = {
	accepted: true,
	window: {
		window_id: 'win-new',
		name: 'kernel upgrade',
		reason: 'kernel upgrade',
		status: 'scheduled',
		start_time: '2027-01-15T11:00:00Z',
		end_time: '2027-01-15T12:00:00Z'
	},
	audit_id: 'audit-1'
};

describe('MaintenanceWindowCreateModal', () => {
	beforeEach(() => {
		vi.mocked(createMaintenanceWindow).mockReset().mockResolvedValue(CREATED);
		vi.mocked(mutateWithRefresh)
			.mockReset()
			.mockImplementation(async (fn: () => Promise<unknown>) => fn());
	});

	afterEach(() => {
		cleanup();
	});

	it('states that windows are coordination records and lists real hosts', () => {
		render(MaintenanceWindowCreateModal, { props: { open: true, hosts: HOSTS } });
		expect(
			screen.getByText(/Creating or cancelling a window does not put a host into maintenance/i)
		).toBeTruthy();
		expect(screen.getByText(/Times are interpreted and submitted as UTC/i)).toBeTruthy();
		expect(screen.getByLabelText(/Start \(UTC\)/i)).toBeTruthy();
		expect(screen.getByLabelText(/End \(UTC\)/i)).toBeTruthy();
		const options = Array.from(byId<HTMLSelectElement>('maintenance-scope').options).map(
			(option) => option.value
		);
		expect(options).toEqual(['', 'node-1', 'node-2']);
	});

	it('reports a host load failure instead of claiming there are no live hosts', () => {
		render(MaintenanceWindowCreateModal, {
			props: { open: true, hosts: [], hostsError: true }
		});
		expect(screen.getByRole('alert').textContent).toContain('Hosts could not be loaded');
		const select = byId<HTMLSelectElement>('maintenance-scope');
		expect(select.disabled).toBe(true);
		expect(select.options[0].textContent?.trim()).toBe('Hosts could not be loaded');
		expect(screen.queryByText('No live hosts available')).toBeNull();
		const submitButton = screen.getByRole('button', { name: /Create window/i }) as HTMLButtonElement;
		expect(submitButton.disabled).toBe(true);
	});

	it('validates form inputs before calling the BFF', async () => {
		render(MaintenanceWindowCreateModal, { props: { open: true, hosts: HOSTS } });
		await submit();
		expect(screen.getByText('Reason is required.')).toBeTruthy();
		expect(screen.getByText('Select a host.')).toBeTruthy();
		expect(createMaintenanceWindow).not.toHaveBeenCalled();

		await fillForm({ start: '2027-01-15T12:00', end: '2027-01-15T11:00' });
		await submit();
		expect(screen.getByText('End time must be after start time.')).toBeTruthy();
		expect(createMaintenanceWindow).not.toHaveBeenCalled();
		expect(mutateWithRefresh).not.toHaveBeenCalled();
	});

	it('submits canonical UTC fields via mutateWithRefresh and reports the created window', async () => {
		const onCreated = vi.fn();
		render(MaintenanceWindowCreateModal, {
			props: { open: true, hosts: HOSTS, onCreated }
		});
		await fillForm({ reason: '  kernel upgrade  ', start: '2027-01-15T11:00' });
		await submit();

		await waitFor(() => expect(onCreated).toHaveBeenCalledWith(CREATED));
		expect(createMaintenanceWindow).toHaveBeenCalledWith(
			{
				reason: 'kernel upgrade',
				scope_kind: 'node',
				scope_id: 'node-1',
				starts_at: '2027-01-15T11:00:00Z',
				ends_at: '2027-01-15T12:00:00Z'
			},
			'test-token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['maintenance:', 'nodes:'],
				skipOperationNormalization: true,
				throwOnRefreshFailure: true,
				successMessage: 'Maintenance window created',
				errorMessage: 'Failed to create maintenance window'
			})
		);
	});

	it('keeps the form open and shows a typed error when submission fails', async () => {
		const onCreated = vi.fn();
		vi.mocked(mutateWithRefresh).mockRejectedValueOnce(
			new BFFError('maintenance window must end in the future', 409, 'WINDOW_IN_PAST')
		);
		render(MaintenanceWindowCreateModal, {
			props: { open: true, hosts: HOSTS, onCreated }
		});
		await fillForm();
		await submit();

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('WINDOW_IN_PAST');
		expect(alert.textContent).toContain('must end in the future');
		expect(onCreated).not.toHaveBeenCalled();
		expect(screen.getByRole('dialog')).toBeTruthy();
		expect(byId('maintenance-reason').value).toBe('kernel upgrade');
	});

	it('disables submission and explains role gating for viewers', () => {
		render(MaintenanceWindowCreateModal, {
			props: {
				open: true,
				hosts: HOSTS,
				disabled: true,
				disabledReason: 'Requires operator or admin role'
			}
		});
		expect(screen.getByText('Requires operator or admin role')).toBeTruthy();
		expect((byId('maintenance-reason') as HTMLInputElement).disabled).toBe(true);
		const submitButton = screen.getByRole('button', { name: /Create window/i }) as HTMLButtonElement;
		expect(submitButton.disabled).toBe(true);
	});

	it('shows pending state and prevents dismissal while submitting', async () => {
		let resolveRequest!: () => void;
		const pending = new Promise<void>((resolve) => {
			resolveRequest = resolve;
		});
		vi.mocked(mutateWithRefresh).mockImplementationOnce(async (fn: () => Promise<unknown>) => {
			await fn();
			await pending;
			return CREATED;
		});
		render(MaintenanceWindowCreateModal, { props: { open: true, hosts: HOSTS } });
		await fillForm();
		await submit();

		await waitFor(() => expect(screen.getByRole('button', { name: /Creating…/i })).toBeTruthy());
		const close = screen.getByRole('button', { name: /Close modal/i }) as HTMLButtonElement;
		expect(close.disabled).toBe(true);
		resolveRequest();
		await waitFor(() => expect(createMaintenanceWindow).toHaveBeenCalled());
	});
});
