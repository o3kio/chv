import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('#lib/bff/node-enrollment.ts', () => ({
	getEnrollmentCapabilities: vi.fn(),
	listEnrollmentInvitations: vi.fn()
}));

import {
	getEnrollmentCapabilities,
	listEnrollmentInvitations
} from '#lib/bff/node-enrollment.ts';
import { BFFError } from '#lib/bff/client.ts';
import { clearCache } from '#lib/stores/api-cache.svelte.ts';
import { buildNodeEnrollmentLoad } from './node-enrollment-load';
import type {
	EnrollmentInvitation,
	NodeEnrollmentCapability
} from '#lib/bff/node-enrollment.ts';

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

const INVITATION: EnrollmentInvitation = {
	invitation_id: 'inv-1',
	node_id: 'hv-01',
	display_name: 'Host 01',
	expected_advertise_addr: '192.0.2.11',
	intent_kind: 'new',
	bootstrap_certificate_serial: 'serial-1',
	bootstrap_not_after: '2027-01-01T00:30:00Z',
	status: 'pending',
	expires_at: '2027-01-01T00:30:00Z',
	created_at: '2027-01-01T00:00:00Z',
	created_by: 'admin',
	consumed_at: null,
	consumed_by_node_id: null,
	cancelled_at: null,
	cancelled_by: null,
	cancel_reason: null
};

describe('buildNodeEnrollmentLoad', () => {
	beforeEach(() => {
		clearCache();
		vi.mocked(getEnrollmentCapabilities).mockReset();
		vi.mocked(listEnrollmentInvitations).mockReset();
	});

	it('loads capabilities and non-secret invitations when available', async () => {
		vi.mocked(getEnrollmentCapabilities).mockResolvedValue({
			schema_version: 1,
			capabilities: CAPABILITY
		});
		vi.mocked(listEnrollmentInvitations).mockResolvedValue({
			schema_version: 1,
			invitations: [INVITATION],
			capabilities: CAPABILITY
		});

		const result = await buildNodeEnrollmentLoad({ token: 'token-1' });

		expect(result.state).toBe('ready');
		expect(result.capabilities).toEqual(CAPABILITY);
		expect(result.invitations).toEqual([INVITATION]);
		expect(listEnrollmentInvitations).toHaveBeenCalledWith('token-1');
	});

	it('reports the server reason and skips invitation listing when unavailable', async () => {
		vi.mocked(getEnrollmentCapabilities).mockResolvedValue({
			schema_version: 1,
			capabilities: {
				...CAPABILITY,
				available: false,
				reason_code: 'NODE_ENROLLMENT_UNAVAILABLE',
				reason: 'Node enrollment requires public control-plane TLS configuration.'
			}
		});

		const result = await buildNodeEnrollmentLoad({ token: 'token-1' });

		expect(result.state).toBe('unavailable');
		expect(result.error).toContain('public control-plane TLS');
		expect(result.invitations).toEqual([]);
		expect(listEnrollmentInvitations).not.toHaveBeenCalled();
	});

	it('maps typed invitation availability errors to unavailable', async () => {
		vi.mocked(getEnrollmentCapabilities).mockResolvedValue({
			schema_version: 1,
			capabilities: CAPABILITY
		});
		vi.mocked(listEnrollmentInvitations).mockRejectedValue(
			new BFFError('node credentials unavailable', 503, 'NODE_ENROLLMENT_CREDENTIALS_UNAVAILABLE')
		);

		const result = await buildNodeEnrollmentLoad({ token: 'token-1' });

		expect(result.state).toBe('unavailable');
		expect(result.capabilities?.available).toBe(false);
		expect(result.error).toContain('node credentials unavailable');
	});

	it('reports a capability load failure as an explicit error state', async () => {
		vi.mocked(getEnrollmentCapabilities).mockRejectedValue(new Error('BFF down'));

		const result = await buildNodeEnrollmentLoad({ token: 'token-1' });

		expect(result.state).toBe('error');
		expect(result.capabilities).toBeNull();
		expect(result.error).toContain('BFF down');
	});
});
