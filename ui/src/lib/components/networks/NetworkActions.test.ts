import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn()
}));

vi.mock('#lib/bff/networks.ts', () => ({
	deleteNetwork: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

import { goto } from '$app/navigation';
import { deleteNetwork } from '#lib/bff/networks.ts';
import { BFFError } from '#lib/bff/client.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import NetworkActions from './NetworkActions.svelte';

const NETWORK_PROPS = {
	networkId: 'net-1',
	networkName: 'default-net',
	exposure: 'private',
	onEdit: vi.fn()
};

describe('NetworkActions delete', () => {
	beforeEach(() => {
		vi.mocked(deleteNetwork).mockReset();
		vi.mocked(mutateWithRefresh).mockReset();
		vi.mocked(goto).mockReset().mockResolvedValue(undefined);
	});

	afterEach(() => {
		cleanup();
	});

	async function openAndConfirmDelete() {
		await fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
		const dialog = await screen.findByRole('dialog', {
			name: 'Delete network "default-net"?'
		});
		expect(deleteNetwork).not.toHaveBeenCalled();
		await fireEvent.click(
			within(dialog).getByRole('button', { name: 'Confirm delete network default-net' })
		);
		return dialog;
	}

	it('submits delete through mutateWithRefresh and returns to the networks list', async () => {
		vi.mocked(deleteNetwork).mockResolvedValue({
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			summary: "Deleted network 'net-1'"
		});
		vi.mocked(mutateWithRefresh).mockImplementation(async (mutator: () => Promise<unknown>) => {
			await mutator();
			return {} as never;
		});

		render(NetworkActions, { props: NETWORK_PROPS });
		const dialog = await openAndConfirmDelete();

		await waitFor(() => expect(deleteNetwork).toHaveBeenCalledTimes(1));
		expect(deleteNetwork).toHaveBeenCalledWith('net-1', 'test-token');
		expect(mutateWithRefresh).toHaveBeenCalledTimes(1);
		const [, options] = vi.mocked(mutateWithRefresh).mock.calls[0] as [
			() => Promise<unknown>,
			Record<string, unknown>
		];
		expect(options).toMatchObject({
			patterns: ['networks:'],
			detailId: 'net-1',
			skipOperationNormalization: true
		});
		// Deliberately no generic override: backend refusal text must surface verbatim.
		expect(options).not.toHaveProperty('errorMessage');
		await waitFor(() => expect(goto).toHaveBeenCalledWith('/networks'));
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(dialog).toBeTruthy();
	});

	it('keeps the dialog open and shows the backend refusal when attachments remain', async () => {
		const refusal = new BFFError(
			'cannot delete network net-1: 1 VM(s) still attached',
			409,
			'CONFLICT'
		);
		vi.mocked(deleteNetwork).mockResolvedValue({
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			summary: "Deleted network 'net-1'"
		});
		vi.mocked(mutateWithRefresh).mockImplementation(async (mutator: () => Promise<unknown>) => {
			await mutator();
			throw refusal;
		});

		render(NetworkActions, { props: NETWORK_PROPS });
		const dialog = await openAndConfirmDelete();

		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('cannot delete network net-1: 1 VM(s) still attached');
		expect(screen.getByRole('dialog', {
			name: 'Delete network "default-net"?'
		})).toBeTruthy();
		expect(goto).not.toHaveBeenCalled();
		expect(deleteNetwork).toHaveBeenCalledWith('net-1', 'test-token');
	});

	it('cancels without calling the delete endpoint and clears a prior refusal', async () => {
		const refusal = new BFFError(
			'cannot delete network net-1: 1 VM(s) still attached',
			409,
			'CONFLICT'
		);
		vi.mocked(deleteNetwork).mockResolvedValue({
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			summary: "Deleted network 'net-1'"
		});
		vi.mocked(mutateWithRefresh).mockImplementation(async (mutator: () => Promise<unknown>) => {
			await mutator();
			throw refusal;
		});

		render(NetworkActions, { props: NETWORK_PROPS });
		const dialog = await openAndConfirmDelete();
		await within(dialog).findByRole('alert');

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

		await fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
		const reopened = await screen.findByRole('dialog', {
			name: 'Delete network "default-net"?'
		});
		expect(within(reopened).queryByRole('alert')).toBeNull();
		expect(deleteNetwork).toHaveBeenCalledTimes(1);
	});
});
