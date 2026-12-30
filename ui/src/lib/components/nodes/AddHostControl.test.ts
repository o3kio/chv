import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({
	beforeNavigate: vi.fn(),
	refreshAll: vi.fn()
}));
vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn() }
}));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredRole: vi.fn(),
	getStoredToken: vi.fn(() => 'test-token')
}));

import { getStoredRole } from '#lib/api/client.ts';
import AddHostControl from './AddHostControl.svelte';
import type { NodeEnrollmentCapability } from '#lib/bff/node-enrollment.ts';

const CAPABILITY: NodeEnrollmentCapability = {
	available: true,
	reason_code: null,
	reason: null,
	topology: 'multi_host',
	invitation_ttl_min_seconds: 300,
	invitation_ttl_default_seconds: 1800,
	invitation_ttl_max_seconds: 3600,
	join_token_ttl_min_seconds: 300,
	join_token_ttl_default_seconds: 1800,
	join_token_ttl_max_seconds: 3600,
	join_token_max_uses: 10,
	control_plane_url: 'https://cp.example.test:8443',
	ca_fingerprint_sha256: 'ab'.repeat(32)
};

describe('AddHostControl gating', () => {
	beforeEach(() => {
		vi.mocked(getStoredRole).mockReset();
	});

	afterEach(() => {
		cleanup();
	});

	it('enables Add host for an admin when enrollment is available and opens the form', async () => {
		vi.mocked(getStoredRole).mockReturnValue('admin');
		render(AddHostControl, {
			props: { loadState: 'ready', capabilities: CAPABILITY, error: null }
		});

		const button = screen.getByRole('button', { name: 'Add host' }) as HTMLButtonElement;
		await waitFor(() => expect(button.disabled).toBe(false));
		expect(screen.queryByTestId('add-host-hint')).toBeNull();

		await fireEvent.click(button);
		expect(screen.getByRole('dialog')).toBeTruthy();
		expect(screen.getByLabelText(/Node ID/)).toBeTruthy();
	});

	it.each(['viewer', 'operator'])('disables Add host with a role hint for %s', async (role) => {
		vi.mocked(getStoredRole).mockReturnValue(role);
		render(AddHostControl, {
			props: { loadState: 'ready', capabilities: CAPABILITY, error: null }
		});

		const button = screen.getByRole('button', { name: /Add host/ }) as HTMLButtonElement;
		await waitFor(() => expect(button.disabled).toBe(true));
		expect(screen.getByTestId('add-host-hint').textContent).toContain('Requires admin role');
	});

	it('disables Add host with the explicit capability reason when unavailable', async () => {
		vi.mocked(getStoredRole).mockReturnValue('admin');
		render(AddHostControl, {
			props: {
				loadState: 'unavailable',
				capabilities: { ...CAPABILITY, available: false },
				error: 'Node enrollment requires public control-plane TLS configuration.'
			}
		});

		const button = screen.getByRole('button', { name: /Add host/ }) as HTMLButtonElement;
		await waitFor(() => expect(button.disabled).toBe(true));
		expect(screen.getByTestId('add-host-hint').textContent).toContain(
			'public control-plane TLS'
		);
	});

	it('disables Add host with the load error reason when capabilities failed', async () => {
		vi.mocked(getStoredRole).mockReturnValue('admin');
		render(AddHostControl, {
			props: { loadState: 'error', capabilities: null, error: 'BFF down' }
		});

		const button = screen.getByRole('button', { name: /Add host/ }) as HTMLButtonElement;
		await waitFor(() => expect(button.disabled).toBe(true));
		expect(screen.getByTestId('add-host-hint').textContent).toContain('BFF down');
	});
});
