import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator())
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));
vi.mock('#lib/bff/node-enrollment.ts', () => ({
	cancelEnrollmentInvitation: vi.fn()
}));

import { cancelEnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
import type { EnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import PendingInvitationsPanel from './PendingInvitationsPanel.svelte';

const PENDING: EnrollmentInvitation = {
	invitation_id: 'inv-pending',
	node_id: 'hv-pending',
	display_name: null,
	expected_advertise_addr: '192.0.2.11',
	intent_kind: 'new',
	bootstrap_certificate_serial: 'serial-1',
	bootstrap_not_after: new Date(Date.now() + 30 * 60_000).toISOString(),
	status: 'pending',
	expires_at: new Date(Date.now() + 20 * 60_000).toISOString(),
	created_at: new Date().toISOString(),
	created_by: 'admin',
	consumed_at: null,
	consumed_by_node_id: null,
	cancelled_at: null,
	cancelled_by: null,
	cancel_reason: null
};

const CONSUMED: EnrollmentInvitation = {
	...PENDING,
	invitation_id: 'inv-consumed',
	node_id: 'hv-consumed',
	status: 'consumed',
	consumed_at: new Date().toISOString(),
	consumed_by_node_id: 'hv-consumed'
};

describe('PendingInvitationsPanel', () => {
	beforeEach(() => {
		vi.mocked(cancelEnrollmentInvitation).mockReset().mockResolvedValue({
			schema_version: 1,
			invitation: {
				...PENDING,
				status: 'cancelled',
				cancelled_at: new Date().toISOString(),
				cancelled_by: 'admin',
				cancel_reason: 'wrong host'
			},
			changed: true
		});
		vi.mocked(mutateWithRefresh).mockClear();
	});

	afterEach(() => {
		cleanup();
	});

	it('shows only pending invitations and hides secrets-status detail from non-admins', () => {
		render(PendingInvitationsPanel, {
			props: { invitations: [PENDING, CONSUMED], role: 'viewer', roleResolved: true }
		});
		expect(screen.getByTestId('pending-enrollment-invitations').textContent).toContain(
			'hv-pending'
		);
		expect(screen.queryByText('hv-consumed')).toBeNull();
		expect(screen.queryByRole('button', { name: /Cancel invitation/ })).toBeNull();
	});

	it('lets an admin cancel a pending invitation with a reason and audit context', async () => {
		const onCancelled = vi.fn();
		render(PendingInvitationsPanel, {
			props: {
				invitations: [PENDING],
				role: 'admin',
				roleResolved: true,
				onCancelled
			} as never
		});
		await fireEvent.click(
			screen.getByRole('button', { name: 'Cancel invitation for hv-pending' })
		);
		expect(screen.getByRole('dialog')).toBeTruthy();
		await fireEvent.input(document.getElementById('cancel-enrollment-reason')!, {
			target: { value: 'wrong host' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Cancel invitation' }));
		await waitFor(() => expect(cancelEnrollmentInvitation).toHaveBeenCalled());
		expect(cancelEnrollmentInvitation).toHaveBeenCalledWith(
			{ invitation_id: 'inv-pending', reason: 'wrong host' },
			'test-token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['nodes:', 'node-enrollment:'],
				operation: expect.objectContaining({
					action: 'node_enrollment_invitation_cancel',
					targetId: 'inv-pending'
				})
			})
		);
	});
});
