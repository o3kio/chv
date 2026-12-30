import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./client', async () => {
	const actual = await vi.importActual<typeof import('./client')>('./client');
	return {
		...actual,
		bffFetch: vi.fn()
	};
});

import { bffFetch } from './client';
import {
	cancelEnrollmentInvitation,
	createEnrollmentInvitation,
	getEnrollmentCapabilities,
	getEnrollmentInvitation,
	listEnrollmentInvitations
} from './node-enrollment';
import {
	BFFEndpoints,
	nodeEnrollmentInvitationEndpoint
} from './endpoints';

describe('node-enrollment BFF wrapper', () => {
	beforeEach(() => {
		vi.mocked(bffFetch).mockReset().mockResolvedValue({});
	});

	it('maps enrollment routes and encodes invitation ids', async () => {
		expect(BFFEndpoints.enrollmentCapabilities).toBe('/v1/nodes/enrollment-capabilities');
		expect(BFFEndpoints.enrollmentInvitations).toBe('/v1/nodes/enrollment-invitations');
		expect(BFFEndpoints.cancelEnrollmentInvitation).toBe(
			'/v1/nodes/enrollment-invitations/cancel'
		);
		expect(nodeEnrollmentInvitationEndpoint('inv/../one')).toBe(
			'/v1/nodes/enrollment-invitations/inv%2F..%2Fone'
		);

		await getEnrollmentCapabilities('token-1');
		expect(bffFetch).toHaveBeenCalledWith('/v1/nodes/enrollment-capabilities', {
			method: 'GET',
			token: 'token-1'
		});

		await listEnrollmentInvitations('token-1');
		expect(bffFetch).toHaveBeenCalledWith('/v1/nodes/enrollment-invitations', {
			method: 'GET',
			token: 'token-1'
		});

		await getEnrollmentInvitation('inv-1', 'token-1');
		expect(bffFetch).toHaveBeenCalledWith(
			'/v1/nodes/enrollment-invitations/inv-1',
			{ method: 'GET', token: 'token-1' }
		);
	});

	it('posts typed create and cancel payloads without query-string secrets', async () => {
		await createEnrollmentInvitation(
			{
				node_id: 'hv-01',
				display_name: 'Host 01',
				expected_advertise_addr: '192.0.2.11',
				expires_in_seconds: 1800
			},
			'token-2'
		);
		expect(bffFetch).toHaveBeenCalledWith('/v1/nodes/enrollment-invitations', {
			method: 'POST',
			body: JSON.stringify({
				node_id: 'hv-01',
				display_name: 'Host 01',
				expected_advertise_addr: '192.0.2.11',
				expires_in_seconds: 1800
			}),
			token: 'token-2'
		});

		await cancelEnrollmentInvitation(
			{ invitation_id: 'inv-2', reason: 'wrong host' },
			'token-2'
		);
		expect(bffFetch).toHaveBeenCalledWith(
			'/v1/nodes/enrollment-invitations/cancel',
			{
				method: 'POST',
				body: JSON.stringify({ invitation_id: 'inv-2', reason: 'wrong host' }),
				token: 'token-2'
			}
		);
	});
});
