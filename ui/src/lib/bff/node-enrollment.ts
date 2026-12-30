/**
 * Online node-enrollment WebUI/BFF client (#1350).
 *
 * The create-invitation response is the ONLY place a join bundle is ever
 * returned. It is one-time sensitive material: callers must keep it only in
 * component memory, must never persist it to storage/toasts/URLs/console, and
 * must clear it on close, route change, unmount, and session reset.
 */

import { bffFetch } from './client';
import { BFFEndpoints, nodeEnrollmentInvitationEndpoint } from './endpoints';

export interface NodeEnrollmentCapability {
	available: boolean;
	reason_code: string | null;
	reason: string | null;
	topology: string;
	invitation_ttl_min_seconds: number;
	invitation_ttl_default_seconds: number;
	invitation_ttl_max_seconds: number;
	join_token_ttl_min_seconds: number;
	join_token_ttl_default_seconds: number;
	join_token_ttl_max_seconds: number;
	join_token_max_uses: number;
	control_plane_url: string | null;
	ca_fingerprint_sha256: string | null;
}

export type EnrollmentInvitationStatus = 'pending' | 'consumed' | 'cancelled' | 'expired' | string;

export interface EnrollmentInvitation {
	invitation_id: string;
	node_id: string;
	display_name: string | null;
	expected_advertise_addr: string;
	intent_kind: string;
	bootstrap_certificate_serial: string;
	bootstrap_not_after: string;
	status: EnrollmentInvitationStatus;
	expires_at: string;
	created_at: string;
	created_by: string;
	consumed_at: string | null;
	consumed_by_node_id: string | null;
	cancelled_at: string | null;
	cancelled_by: string | null;
	cancel_reason: string | null;
}

/** One-time join bundle. Never render the private key or bootstrap token. */
export interface JoinBundle {
	schema_version: number;
	control_plane_url: string;
	node_id: string;
	expected_advertise_addr: string;
	expires_at: string;
	ca_fingerprint_sha256: string;
	node_ca_fingerprint_sha256: string;
	cp_server_ca_pem: string;
	cp_client_ca_pem: string;
	node_ca_pem: string;
	bootstrap_certificate_pem: string;
	bootstrap_certificate_serial: string;
	bootstrap_private_key_pem: string;
	bootstrap_token: string;
}

export interface EnrollmentCapabilitiesResponse {
	schema_version: number;
	capabilities: NodeEnrollmentCapability;
}

export interface ListEnrollmentInvitationsResponse {
	schema_version: number;
	invitations: EnrollmentInvitation[];
	capabilities?: NodeEnrollmentCapability;
}

export interface GetEnrollmentInvitationResponse {
	schema_version: number;
	invitation: EnrollmentInvitation;
}

export interface CreateEnrollmentInvitationRequest {
	node_id: string;
	display_name?: string | null;
	expected_advertise_addr: string;
	expires_in_seconds?: number;
}

export interface CreateEnrollmentInvitationResponse {
	schema_version: number;
	invitation: EnrollmentInvitation;
	bundle_filename: string;
	join_bundle: JoinBundle;
}

export interface CancelEnrollmentInvitationRequest {
	invitation_id: string;
	reason?: string | null;
}

export interface CancelEnrollmentInvitationResponse {
	schema_version: number;
	invitation: EnrollmentInvitation;
	changed: boolean;
}

export async function getEnrollmentCapabilities(
	token?: string
): Promise<EnrollmentCapabilitiesResponse> {
	return bffFetch<EnrollmentCapabilitiesResponse>(BFFEndpoints.enrollmentCapabilities, {
		method: 'GET',
		token
	});
}

export async function listEnrollmentInvitations(
	token?: string
): Promise<ListEnrollmentInvitationsResponse> {
	return bffFetch<ListEnrollmentInvitationsResponse>(BFFEndpoints.enrollmentInvitations, {
		method: 'GET',
		token
	});
}

export async function getEnrollmentInvitation(
	invitationId: string,
	token?: string
): Promise<GetEnrollmentInvitationResponse> {
	return bffFetch<GetEnrollmentInvitationResponse>(
		nodeEnrollmentInvitationEndpoint(invitationId),
		{
			method: 'GET',
			token
		}
	);
}

export async function createEnrollmentInvitation(
	req: CreateEnrollmentInvitationRequest,
	token?: string
): Promise<CreateEnrollmentInvitationResponse> {
	return bffFetch<CreateEnrollmentInvitationResponse>(BFFEndpoints.enrollmentInvitations, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function cancelEnrollmentInvitation(
	req: CancelEnrollmentInvitationRequest,
	token?: string
): Promise<CancelEnrollmentInvitationResponse> {
	return bffFetch<CancelEnrollmentInvitationResponse>(
		BFFEndpoints.cancelEnrollmentInvitation,
		{
			method: 'POST',
			body: JSON.stringify(req),
			token
		}
	);
}
