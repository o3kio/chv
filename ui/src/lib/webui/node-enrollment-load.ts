import { getEnrollmentCapabilities, listEnrollmentInvitations } from '#lib/bff/node-enrollment.ts';
import type {
	EnrollmentInvitation,
	NodeEnrollmentCapability
} from '#lib/bff/node-enrollment.ts';
import { cachedFetch } from '#lib/stores/api-cache.svelte.ts';

export const ENROLLMENT_CAPABILITIES_CACHE_KEY = 'node-enrollment:capabilities';
export const ENROLLMENT_INVITATIONS_CACHE_KEY = 'node-enrollment:invitations';
/** Enrollment status is short-lived and never populated with one-time secrets. */
const ENROLLMENT_STATUS_TTL_MS = 5_000;

export type NodeEnrollmentOverview = {
	state: 'ready' | 'unavailable' | 'error';
	capabilities: NodeEnrollmentCapability | null;
	invitations: EnrollmentInvitation[];
	error: string | null;
};

function errorCode(err: unknown): string {
	if (err && typeof err === 'object' && 'code' in err) {
		const code = (err as { code?: unknown }).code;
		if (typeof code === 'string') return code;
	}
	return '';
}

function errorMessage(err: unknown, fallback: string): string {
	if (err instanceof Error && err.message) return err.message;
	return fallback;
}

/**
 * Fetch non-secret enrollment capability + invitation status for `/nodes`.
 * Failures degrade to an explicit unavailable/error model so the Hosts
 * inventory still renders and the UI never offers a form that fails late.
 */
export async function buildNodeEnrollmentLoad({
	token
}: {
	token: string | undefined;
}): Promise<NodeEnrollmentOverview> {
	let capabilities: NodeEnrollmentCapability | null = null;
	try {
		const res = await cachedFetch(
			ENROLLMENT_CAPABILITIES_CACHE_KEY,
			() => getEnrollmentCapabilities(token),
			ENROLLMENT_STATUS_TTL_MS
		);
		capabilities = res.capabilities ?? null;
	} catch (err) {
		return {
			state: 'error',
			capabilities: null,
			invitations: [],
			error: errorMessage(err, 'Node enrollment status could not be loaded.')
		};
	}

	if (!capabilities?.available) {
		return {
			state: 'unavailable',
			capabilities,
			invitations: [],
			error: capabilities?.reason ?? 'Node enrollment is unavailable on this control plane.'
		};
	}

	try {
		const res = await cachedFetch(
			ENROLLMENT_INVITATIONS_CACHE_KEY,
			() => listEnrollmentInvitations(token),
			ENROLLMENT_STATUS_TTL_MS
		);
		return {
			state: 'ready',
			capabilities: res.capabilities ?? capabilities,
			invitations: res.invitations ?? [],
			error: null
		};
	} catch (err) {
		const code = errorCode(err);
		const message = errorMessage(err, 'Enrollment invitations could not be loaded.');
		if (code === 'NODE_ENROLLMENT_UNAVAILABLE' || code === 'NODE_ENROLLMENT_CREDENTIALS_UNAVAILABLE') {
			return {
				state: 'unavailable',
				capabilities: capabilities ? { ...capabilities, available: false, reason_code: code, reason: message } : null,
				invitations: [],
				error: message
			};
		}
		return {
			state: 'error',
			capabilities,
			invitations: [],
			error: message
		};
	}
}
