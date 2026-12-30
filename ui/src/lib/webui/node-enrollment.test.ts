import { describe, expect, it } from 'vitest';
import {
	bundleInstallCommand,
	formatEnrollmentCountdown,
	formatSha256Fingerprint,
	invitationStatusLabel,
	isPendingInvitation,
	isTerminalInvitationStatus,
	normalizeUnicastIp,
	pendingInvitations,
	validateCancelReason,
	validateDisplayName,
	validateNodeId
} from './node-enrollment';
import type { EnrollmentInvitation } from '#lib/bff/node-enrollment.ts';

function invitation(
	id: string,
	status: EnrollmentInvitation['status']
): EnrollmentInvitation {
	return {
		invitation_id: id,
		node_id: `node-${id}`,
		display_name: null,
		expected_advertise_addr: '192.0.2.11',
		intent_kind: 'new',
		bootstrap_certificate_serial: 'serial',
		bootstrap_not_after: '2027-01-01T00:00:00Z',
		status,
		expires_at: '2027-01-01T00:00:00Z',
		created_at: '2026-12-29T00:00:00Z',
		created_by: 'admin',
		consumed_at: null,
		consumed_by_node_id: null,
		cancelled_at: null,
		cancelled_by: null,
		cancel_reason: null
	};
}

describe('node enrollment validation helpers', () => {
	it('validates node ids with the installer/helper strict regex and length', () => {
		expect(validateNodeId(' hv-01 ')).toBeNull();
		expect(validateNodeId('a')).toBeNull();
		expect(validateNodeId('a.b_c-d')).toBeNull();
		expect(validateNodeId('a'.repeat(253))).toBeNull();
		expect(validateNodeId('a'.repeat(254))).toMatch(/at most 253/);
		expect(validateNodeId('')).toMatch(/required/);
		expect(validateNodeId('.hidden')).toMatch(/start and end/);
		expect(validateNodeId('host-')).toMatch(/start and end/);
		expect(validateNodeId('host name')).toMatch(/letters, digits/);
		expect(validateNodeId('host/name')).toMatch(/letters, digits/);
		expect(validateNodeId('hé')).toMatch(/letters, digits/);
	});

	it('validates optional display names and cancel reasons by UTF-8 bytes and controls', () => {
		expect(validateDisplayName('')).toBeNull();
		expect(validateDisplayName('  Rack A  ')).toBeNull();
		expect(validateDisplayName('é'.repeat(64))).toBeNull();
		expect(validateDisplayName('é'.repeat(65))).toMatch(/128 bytes/);
		expect(validateDisplayName('bad\u0000name')).toMatch(/control/);
		expect(validateCancelReason('')).toBeNull();
		expect(validateCancelReason('x'.repeat(512))).toBeNull();
		expect(validateCancelReason('x'.repeat(513))).toMatch(/512 bytes/);
		expect(validateCancelReason('bad\nreason')).toMatch(/control/);
	});

	it('canonicalizes and accepts only unicast advertise IP literals', () => {
		expect(normalizeUnicastIp('192.0.2.11')).toEqual({ value: '192.0.2.11', error: null });
		expect(normalizeUnicastIp('2001:0db8::1')).toEqual({
			value: '2001:db8::1',
			error: null
		});

		for (const rejected of [
			'',
			'localhost',
			'192.0.2',
			'192.168.01.1',
			'127.0.0.1',
			'0.0.0.0',
			'169.254.1.2',
			'224.0.0.1',
			'239.1.1.1',
			'255.255.255.255',
			'::1',
			'::',
			'fe80::1',
			'fe80:0:0:0:0:0:0:1',
			'ff02::1',
			'not::valid::ip'
		]) {
			const result = normalizeUnicastIp(rejected);
			expect(result.value, rejected).toBeNull();
			expect(result.error, rejected).toBeTruthy();
		}
	});

	it('formats countdowns, fingerprints, statuses and commands safely', () => {
		expect(formatEnrollmentCountdown('2027-01-01T00:00:00Z', Date.parse('2026-12-31T23:58:30Z'))).toBe(
			'expires in 1:30'
		);
		expect(formatEnrollmentCountdown('2027-01-01T00:00:00Z', Date.parse('2027-01-01T00:00:00Z'))).toBe(
			'expired'
		);
		expect(formatEnrollmentCountdown('not-a-date', Date.parse('2027-01-01T00:00:00Z'))).toBe(
			'expired'
		);

		expect(formatSha256Fingerprint('aa'.repeat(32))).toBe(
			Array.from({ length: 32 }, () => 'AA').join(':')
		);
		expect(formatSha256Fingerprint('not-a-fingerprint')).toBe('not-a-fingerprint');

		expect(invitationStatusLabel('pending')).toBe('Pending');
		expect(invitationStatusLabel('consumed')).toBe('Consumed');
		expect(invitationStatusLabel('cancelled')).toBe('Cancelled');
		expect(invitationStatusLabel('expired')).toBe('Expired');
		expect(invitationStatusLabel('custom')).toBe('custom');

		expect(isPendingInvitation('pending')).toBe(true);
		expect(isTerminalInvitationStatus('pending')).toBe(false);
		expect(isTerminalInvitationStatus('consumed')).toBe(true);
		expect(
			pendingInvitations([
				invitation('1', 'pending'),
				invitation('2', 'consumed'),
				invitation('3', 'cancelled')
			]).map((row) => row.invitation_id)
		).toEqual(['1']);

		expect(bundleInstallCommand("chv-join-hv-01.chvjoin")).toBe(
			"sudo ./install.sh --role=node --join-bundle '/root/chv-join-hv-01.chvjoin'"
		);
		expect(bundleInstallCommand("a'b")).toBe(
			"sudo ./install.sh --role=node --join-bundle '/root/a'\\''b'"
		);
	});
});
