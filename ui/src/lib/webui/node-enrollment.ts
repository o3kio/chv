/**
 * Pure validation and presentation helpers for the WebUI "Add host"
 * enrollment flow (#1350). Mirrors the server/installer node-id, display-name,
 * and unicast-address validation so malformed input fails before a request.
 */

import type {
	EnrollmentInvitation,
	EnrollmentInvitationStatus
} from '#lib/bff/node-enrollment.ts';

export const NODE_ID_MAX_LENGTH = 253;
export const NODE_ID_PATTERN = /^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$/;
export const DISPLAY_NAME_MAX_BYTES = 128;
export const CANCEL_REASON_MAX_BYTES = 512;

export function validateNodeId(raw: string): string | null {
	const value = raw.trim();
	if (!value) return 'Node ID is required.';
	if (value.length > NODE_ID_MAX_LENGTH) {
		return `Node ID must be at most ${NODE_ID_MAX_LENGTH} characters.`;
	}
	if (!NODE_ID_PATTERN.test(value)) {
		return 'Use letters, digits, dots, underscores, or hyphens; start and end with a letter or digit.';
	}
	return null;
}

function utf8ByteLength(value: string): number {
	return new TextEncoder().encode(value).length;
}

export function validateDisplayName(raw: string): string | null {
	const value = raw.trim();
	if (!value) return null;
	if (utf8ByteLength(value) > DISPLAY_NAME_MAX_BYTES) {
		return `Display name must be at most ${DISPLAY_NAME_MAX_BYTES} bytes.`;
	}
	if (/\p{Cc}/u.test(value)) {
		return 'Display name must not contain control characters.';
	}
	return null;
}

export function validateCancelReason(raw: string): string | null {
	const value = raw.trim();
	if (!value) return null;
	if (utf8ByteLength(value) > CANCEL_REASON_MAX_BYTES) {
		return `Reason must be at most ${CANCEL_REASON_MAX_BYTES} bytes.`;
	}
	if (/\p{Cc}/u.test(value)) {
		return 'Reason must not contain control characters.';
	}
	return null;
}

function parseIpv4Octets(value: string): number[] | null {
	const parts = value.split('.');
	if (parts.length !== 4) return null;
	const octets: number[] = [];
	for (const part of parts) {
		if (!/^(0|[1-9][0-9]{0,2})$/.test(part)) return null;
		const octet = Number(part);
		if (!Number.isInteger(octet) || octet < 0 || octet > 255) return null;
		octets.push(octet);
	}
	return octets;
}

function isUnicastIpv4(octets: number[]): boolean {
	const [a, b] = octets;
	if (a === 127) return false; // loopback
	if (octets.every((o) => o === 0)) return false; // unspecified
	if (a === 169 && b === 254) return false; // link-local
	if (a >= 224 && a <= 239) return false; // multicast
	if (octets.every((o) => o === 255)) return false; // broadcast
	return true;
}

function parseIpv6Canonical(value: string): string | null {
	if (!value.includes(':') || !/^[0-9A-Fa-f:.]+$/.test(value)) return null;
	try {
		const url = new URL(`http://[${value}]/`);
		const host = url.hostname;
		if (!host.startsWith('[') || !host.endsWith(']')) return null;
		const canonical = host.slice(1, -1).toLowerCase();
		return canonical.includes(':') ? canonical : null;
	} catch {
		return null;
	}
}

function isUnicastIpv6(canonical: string): boolean {
	if (canonical === '::' || canonical === '::1') return false; // unspecified/loopback
	if (canonical.startsWith('ff')) return false; // multicast ff00::/8
	const firstGroup = canonical.split(':')[0];
	if (firstGroup) {
		const first = parseInt(firstGroup, 16);
		// RFC 4291 fe80::/10 (first 10 bits 1111111010).
		if ((first & 0xffc0) === 0xfe80) return false;
	}
	return true;
}

export type UnicastIpResult = { value: string; error: null } | { value: null; error: string };

/** Parse and canonicalize a unicast IPv4/IPv6 literal for advertise address. */
export function normalizeUnicastIp(raw: string): UnicastIpResult {
	const value = raw.trim();
	if (!value) {
		return { value: null, error: 'Management IP is required.' };
	}
	if (value.includes(':')) {
		const canonical = parseIpv6Canonical(value);
		if (!canonical) {
			return { value: null, error: 'Enter a valid IPv6 address.' };
		}
		if (!isUnicastIpv6(canonical)) {
			return {
				value: null,
				error:
					'Enter a unicast address (not loopback, unspecified, link-local, or multicast).'
			};
		}
		return { value: canonical, error: null };
	}
	const octets = parseIpv4Octets(value);
	if (!octets) {
		return { value: null, error: 'Enter a valid IPv4 or IPv6 address.' };
	}
	if (!isUnicastIpv4(octets)) {
		return {
			value: null,
			error: 'Enter a unicast address (not loopback, unspecified, link-local, multicast, or broadcast).'
		};
	}
	return { value: octets.join('.'), error: null };
}

export function formatEnrollmentCountdown(
	expiresAt: string | number | null | undefined,
	nowMs: number = Date.now()
): string {
	const expiresAtMs =
		typeof expiresAt === 'number' ? expiresAt : Date.parse(expiresAt ?? '');
	if (!Number.isFinite(expiresAtMs) || expiresAtMs <= nowMs) return 'expired';
	const totalSeconds = Math.ceil((expiresAtMs - nowMs) / 1000);
	const minutes = Math.floor(totalSeconds / 60);
	const seconds = totalSeconds % 60;
	return `expires in ${minutes}:${String(seconds).padStart(2, '0')}`;
}

export function invitationStatusLabel(status: EnrollmentInvitationStatus): string {
	switch (status) {
		case 'pending':
			return 'Pending';
		case 'consumed':
			return 'Consumed';
		case 'cancelled':
			return 'Cancelled';
		case 'expired':
			return 'Expired';
		default:
			return status || 'Unknown';
	}
}

export function isPendingInvitation(status: EnrollmentInvitationStatus): boolean {
	return status === 'pending';
}

export function isTerminalInvitationStatus(status: EnrollmentInvitationStatus): boolean {
	return status !== 'pending';
}

export function pendingInvitations(
	invitations: EnrollmentInvitation[]
): EnrollmentInvitation[] {
	return invitations.filter((invitation) => isPendingInvitation(invitation.status));
}

export function formatSha256Fingerprint(fingerprint: string): string {
	const trimmed = fingerprint.trim();
	if (!/^[0-9A-Fa-f]{64}$/.test(trimmed)) return trimmed;
	return trimmed
		.toUpperCase()
		.match(/.{2}/g)!
		.join(':');
}

function shellSingleQuote(value: string): string {
	return `'${value.replace(/'/g, `'\\''`)}'`;
}

/** Copyable install command for a downloaded join bundle (paths/flags only). */
export function bundleInstallCommand(filename: string): string {
	const safeName = filename.trim() || 'chv-join-bundle.chvjoin';
	return `sudo ./install.sh --role=node --join-bundle ${shellSingleQuote(`/root/${safeName}`)}`;
}

export function enrollmentErrorMessage(err: unknown, fallback: string): string {
	if (!(err instanceof Error)) return fallback;
	const code =
		'code' in err && typeof (err as { code?: unknown }).code === 'string'
			? (err as { code: string }).code
			: '';
	const message = err.message || fallback;
	if (code && !message.includes(code)) return `${code}: ${message}`;
	return message;
}
