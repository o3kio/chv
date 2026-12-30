import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const beforeNavigateMock = vi.fn();
vi.mock('$app/navigation', () => ({
	beforeNavigate: (...args: unknown[]) => beforeNavigateMock(...args),
	refreshAll: vi.fn()
}));
vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn() }
}));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator())
}));
vi.mock('#lib/stores/toast.svelte.ts', () => ({
	toast: { error: vi.fn(), success: vi.fn(), info: vi.fn() }
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));
vi.mock('#lib/bff/node-enrollment.ts', () => ({
	createEnrollmentInvitation: vi.fn(),
	getEnrollmentInvitation: vi.fn()
}));

import {
	createEnrollmentInvitation,
	getEnrollmentInvitation
} from '#lib/bff/node-enrollment.ts';
import type {
	CreateEnrollmentInvitationResponse,
	EnrollmentInvitation,
	GetEnrollmentInvitationResponse,
	JoinBundle,
	NodeEnrollmentCapability
} from '#lib/bff/node-enrollment.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { notifySessionReset } from '#lib/stores/session-reset.ts';
import AddHostModal from './AddHostModal.svelte';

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
	ca_fingerprint_sha256: 'aa'.repeat(32)
};

const INVITATION: EnrollmentInvitation = {
	invitation_id: 'inv-1',
	node_id: 'hv-01',
	display_name: 'Host 01',
	expected_advertise_addr: '192.0.2.11',
	intent_kind: 'new',
	bootstrap_certificate_serial: 'serial-1',
	bootstrap_not_after: '2027-01-01T00:35:00Z',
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

const BUNDLE: JoinBundle = {
	schema_version: 1,
	control_plane_url: 'https://cp.example.test:8443',
	node_id: 'hv-01',
	expected_advertise_addr: '192.0.2.11',
	expires_at: INVITATION.expires_at,
	ca_fingerprint_sha256: 'aa'.repeat(32),
	node_ca_fingerprint_sha256: 'bb'.repeat(32),
	cp_server_ca_pem: '-----BEGIN CERTIFICATE-----\nCP\n-----END CERTIFICATE-----\n',
	cp_client_ca_pem: '-----BEGIN CERTIFICATE-----\nCLIENT\n-----END CERTIFICATE-----\n',
	node_ca_pem: '-----BEGIN CERTIFICATE-----\nNODE\n-----END CERTIFICATE-----\n',
	bootstrap_certificate_pem: '-----BEGIN CERTIFICATE-----\nBOOT\n-----END CERTIFICATE-----\n',
	bootstrap_certificate_serial: 'serial-1',
	bootstrap_private_key_pem: 'SECRET-BOOTSTRAP-PRIVATE-KEY',
	bootstrap_token: `chv_jinv_${'ab'.repeat(32)}`
};

const CREATED: CreateEnrollmentInvitationResponse = {
	schema_version: 1,
	invitation: INVITATION,
	bundle_filename: 'chv-join-hv-01.chvjoin',
	join_bundle: BUNDLE
};

function byId<T extends HTMLElement = HTMLInputElement>(id: string): T {
	const element = document.getElementById(id);
	if (!element) throw new Error(`#${id} is not rendered`);
	return element as T;
}

async function fillIdentity(values?: {
	nodeId?: string;
	advertise?: string;
	displayName?: string;
}) {
	await fireEvent.input(byId('add-host-node-id'), {
		target: { value: values?.nodeId ?? 'hv-01' }
	});
	await fireEvent.input(byId('add-host-advertise-addr'), {
		target: { value: values?.advertise ?? '192.0.2.11' }
	});
	await fireEvent.input(byId('add-host-display-name'), {
		target: { value: values?.displayName ?? 'Host 01' }
	});
}

async function submitIdentity() {
	await fireEvent.submit(byId<HTMLFormElement>('add-host-form'));
}

describe('AddHostModal', () => {
	const originalSetTimeout = globalThis.setTimeout;

	beforeEach(() => {
		beforeNavigateMock.mockReset();
		vi.mocked(createEnrollmentInvitation).mockReset().mockResolvedValue(CREATED);
		vi.mocked(getEnrollmentInvitation).mockReset();
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		vi.mocked(mutateWithRefresh).mockClear();
		vi.spyOn(globalThis, 'setTimeout').mockImplementation(((
			handler: TimerHandler,
			timeout?: number,
			...args: unknown[]
		) => {
			const effective = timeout === 3000 ? 5 : timeout;
			return originalSetTimeout(handler, effective, ...args);
		}) as typeof setTimeout);
	});

	afterEach(() => {
		cleanup();
		vi.restoreAllMocks();
	});

	it('does not issue an invitation on open and validates identity before calling the BFF', async () => {
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		expect(createEnrollmentInvitation).not.toHaveBeenCalled();

		await submitIdentity();
		expect(screen.getByText('Node ID is required.')).toBeTruthy();
		expect(screen.getByText('Management IP is required.')).toBeTruthy();
		expect(createEnrollmentInvitation).not.toHaveBeenCalled();

		await fillIdentity({ nodeId: 'bad id', advertise: '127.0.0.1' });
		await submitIdentity();
		expect(screen.getByText(/Use letters, digits/)).toBeTruthy();
		expect(screen.getByText(/unicast address/)).toBeTruthy();
		expect(createEnrollmentInvitation).not.toHaveBeenCalled();
		expect(mutateWithRefresh).not.toHaveBeenCalled();
	});

	it('creates an invitation through mutateWithRefresh, shows a non-secret one-time bundle, and clears it on continue', async () => {
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity({ nodeId: '  hv-01  ', advertise: '192.0.2.11', displayName: '  Host 01  ' });
		await submitIdentity();

		await screen.findByTestId('join-bundle-panel');
		expect(createEnrollmentInvitation).toHaveBeenCalledWith(
			{
				node_id: 'hv-01',
				display_name: 'Host 01',
				expected_advertise_addr: '192.0.2.11'
			},
			'test-token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['nodes:', 'node-enrollment:'],
				skipOperationNormalization: true,
				operation: expect.objectContaining({
					action: 'node_enrollment_invitation_create',
					targetKind: 'node_enrollment_invitation',
					targetId: 'hv-01'
				})
			})
		);
		expect(screen.getByText(/Shown once/)).toBeTruthy();
		expect(screen.getByTestId('join-bundle-command').textContent).toContain(
			"--join-bundle '/root/chv-join-hv-01.chvjoin'"
		);
		expect(screen.getByText(/console disabled\/unavailable/i)).toBeTruthy();
		expect(document.body.textContent).not.toContain(BUNDLE.bootstrap_private_key_pem);
		expect(document.body.textContent).not.toContain(BUNDLE.bootstrap_token);
		expect(window.localStorage.length).toBe(0);
		expect(window.sessionStorage.length).toBe(0);

		await fireEvent.click(screen.getByRole('button', { name: /I saved it/ }));
		expect(screen.queryByTestId('join-bundle-panel')).toBeNull();
		expect(screen.getByTestId('add-host-status-panel').textContent).toContain(
			'Waiting for hv-01 to join'
		);
	});

	it('downloads the bundle via a blob URL and revokes it immediately', async () => {
		const createObjectURL = vi.fn(() => 'blob:chv-bundle');
		const revokeObjectURL = vi.fn();
		vi.stubGlobal('URL', Object.assign(URL, { createObjectURL, revokeObjectURL }));
		const clickSpy = vi
			.spyOn(HTMLAnchorElement.prototype, 'click')
			.mockImplementation(() => undefined);

		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity();
		await submitIdentity();
		await screen.findByTestId('join-bundle-panel');

		await fireEvent.click(screen.getByRole('button', { name: /Download join bundle/ }));
		expect(createObjectURL).toHaveBeenCalledTimes(1);
		expect(createObjectURL).toHaveBeenCalledWith(expect.any(Blob));
		expect(revokeObjectURL).toHaveBeenCalledWith('blob:chv-bundle');
		expect(clickSpy).toHaveBeenCalled();
	});

	it('clears the one-time bundle on route change and session reset', async () => {
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity();
		await submitIdentity();
		await screen.findByTestId('join-bundle-panel');

		const navigate = beforeNavigateMock.mock.calls.at(-1)?.[0] as (() => void) | undefined;
		expect(navigate).toBeTypeOf('function');
		navigate?.();
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(screen.queryByTestId('join-bundle-panel')).toBeNull();

		cleanup();
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity();
		await submitIdentity();
		await screen.findByTestId('join-bundle-panel');
		notifySessionReset();
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('polls to consumed, ignores responses after close, and refreshes nodes', async () => {
		vi.mocked(getEnrollmentInvitation).mockResolvedValue({
			schema_version: 1,
			invitation: {
				...INVITATION,
				status: 'consumed',
				consumed_at: new Date().toISOString(),
				consumed_by_node_id: 'hv-01'
			}
		});
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity();
		await submitIdentity();
		await screen.findByTestId('join-bundle-panel');
		await waitFor(() =>
			expect(screen.getByTestId('add-host-status-panel').textContent).toContain(
				'joined the cluster'
			)
		);
		expect(getEnrollmentInvitation).toHaveBeenCalledWith('inv-1', 'test-token');
		expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith({
			patterns: ['nodes:', 'node-enrollment:']
		});
		expect(screen.getByRole('link', { name: 'View host' }).getAttribute('href')).toBe(
			'/nodes/hv-01'
		);
	});

	it('stops polling and ignores a late response after the modal closes', async () => {
		let resolvePoll!: (value: GetEnrollmentInvitationResponse) => void;
		const pollPromise = new Promise<GetEnrollmentInvitationResponse>((resolve) => {
			resolvePoll = resolve;
		});
		vi.mocked(getEnrollmentInvitation).mockImplementation(() => pollPromise);
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity();
		await submitIdentity();
		await screen.findByTestId('join-bundle-panel');
		await waitFor(() => expect(getEnrollmentInvitation).toHaveBeenCalled());

		await fireEvent.click(screen.getByRole('button', { name: 'Close modal' }));
		expect(screen.queryByRole('dialog')).toBeNull();
		resolvePoll({
			schema_version: 1,
			invitation: { ...INVITATION, status: 'consumed', consumed_by_node_id: 'hv-01' }
		});
		await new Promise((resolve) => originalSetTimeout(resolve, 20));
		expect(liveState.invalidateAndRefresh).not.toHaveBeenCalled();
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('shows expired status and offers reissue with the previous identity prefilled', async () => {
		vi.mocked(getEnrollmentInvitation).mockResolvedValue({
			schema_version: 1,
			invitation: { ...INVITATION, status: 'expired' }
		});
		render(AddHostModal, {
			props: { open: true, capabilities: CAPABILITY }
		});
		await fillIdentity();
		await submitIdentity();
		await screen.findByTestId('join-bundle-panel');
		await waitFor(() =>
			expect(screen.getByTestId('add-host-status-panel').textContent).toContain(
				'is expired'
			)
		);
		await fireEvent.click(screen.getByRole('button', { name: 'Issue new invitation' }));
		expect(createEnrollmentInvitation).toHaveBeenCalledTimes(1);
		expect(byId('add-host-node-id').value).toBe('hv-01');
		expect(byId('add-host-advertise-addr').value).toBe('192.0.2.11');
		expect(byId('add-host-display-name').value).toBe('Host 01');
	});
});
