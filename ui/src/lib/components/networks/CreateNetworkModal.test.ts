import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import CreateNetworkModal from './CreateNetworkModal.svelte';
import { createNetwork, updateNetwork } from '#lib/bff/networks.ts';
import { BFFError } from '#lib/bff/client.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import type { NetworkDetailModel } from '#lib/bff/types.ts';

vi.mock('#lib/bff/networks.ts', () => ({
	createNetwork: vi.fn(),
	updateNetwork: vi.fn()
}));

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator())
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

const NETWORK: NetworkDetailModel = {
	network_id: 'net-tagged',
	name: 'tagged-net',
	scope: 'fleet',
	health: 'healthy',
	exposure: 'private',
	policy: 'default',
	cidr: '10.0.0.0/24',
	gateway: '10.0.0.1',
	dhcp_enabled: false,
	ipam_mode: 'internal',
	is_default: false,
	bridge_name: 'br-net-tagged',
	bridge: 'br-net-tagged',
	vlan_id: 200,
	uplink_iface: 'eno1',
	uplink: 'eno1',
	l2_segment_id: 'rack-a/leaf1',
	mtu: 1500,
	dhcp_mode: 'external',
	migratable: false,
	untagged: false,
	role: 'tenant',
	attached_vms: [],
	created_at: '2026-12-11T00:00:00Z',
	last_task: '',
	alerts: 0
};

const NETWORK_NO_SEGMENT: NetworkDetailModel = {
	...NETWORK,
	network_id: 'net-no-segment',
	name: 'no-segment-net',
	l2_segment_id: null
};

const NETWORK_NATIVE: NetworkDetailModel = {
	...NETWORK,
	network_id: 'net-native',
	name: 'native-net',
	vlan_id: null,
	uplink_iface: 'eno1',
	uplink: 'eno1',
	l2_segment_id: null,
	mtu: 1400,
	dhcp_mode: 'none',
	untagged: true
};

function byId<T extends HTMLElement = HTMLInputElement>(id: string): T {
	const element = document.getElementById(id);
	if (!element) throw new Error(`#${id} is not rendered`);
	return element as T;
}

function form(): HTMLFormElement {
	return byId<HTMLFormElement>('create-network-form');
}

async function setValue(id: string, value: string) {
	await fireEvent.input(byId(id), { target: { value } });
}

async function selectValue(id: string, value: string) {
	await fireEvent.change(byId<HTMLSelectElement>(id), { target: { value } });
}

async function submit() {
	await fireEvent.submit(form());
}

async function fillTagged(vlan = '100', mtu = '1500') {
	await setValue('network-name', 'tagged-net');
	await selectValue('network-access-mode', 'tagged');
	await setValue('network-vlan-id', vlan);
	await setValue('network-uplink', 'eno1');
	await setValue('network-mtu', mtu);
}

describe('CreateNetworkModal access-mode fields', () => {
	beforeEach(() => {
		vi.mocked(createNetwork).mockReset().mockResolvedValue({ network_id: 'net-created' });
		vi.mocked(updateNetwork).mockReset().mockResolvedValue({ network_id: 'net-updated' });
		vi.mocked(mutateWithRefresh).mockClear();
	});

	afterEach(() => {
		cleanup();
	});

	it('renders the VLAN/access fields when tagged mode is selected', async () => {
		render(CreateNetworkModal, { props: { open: true } });

		expect(screen.getByLabelText(/Access Mode/)).toBeTruthy();
		await selectValue('network-access-mode', 'tagged');

		expect(screen.getByLabelText(/VLAN ID/)).toBeTruthy();
		expect(screen.getByLabelText(/Uplink Interface/)).toBeTruthy();
		expect(screen.getByLabelText(/^MTU/)).toBeTruthy();
		expect(screen.getByLabelText(/DHCP Mode/)).toBeTruthy();
		expect(screen.getByLabelText(/L2 Segment/)).toBeTruthy();
		expect(screen.getByLabelText(/Migratable/)).toBeTruthy();
		expect(screen.getByLabelText(/Network Role/)).toBeTruthy();
		expect(screen.getByLabelText(/Untagged/)).toBeTruthy();
	});

	it('sends no E03 fields for a bridge create', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await setValue('network-name', 'bridge-net');

		await submit();

		await waitFor(() => expect(createNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createNetwork).mock.calls[0][0];
		expect(payload).toEqual({
			name: 'bridge-net',
			cidr: '10.0.0.0/24',
			gateway: '10.0.0.1',
			bridge_name: 'chvbr0',
			dhcp_enabled: true,
			ipam_mode: 'internal',
			is_default: false
		});
	});

	it('rejects VLAN IDs outside 1..4094 before calling the BFF', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('0');

		for (const vlan of ['0', '4095']) {
			await setValue('network-vlan-id', vlan);
			await submit();
			expect(screen.getByText('VLAN ID must be between 1 and 4094')).toBeTruthy();
		}

		expect(createNetwork).not.toHaveBeenCalled();
	});

	it('rejects MTU values outside 1280..9000 before calling the BFF', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100', '1279');

		for (const mtu of ['1279', '9001']) {
			await setValue('network-mtu', mtu);
			await submit();
			expect(screen.getByText('MTU must be between 1280 and 9000')).toBeTruthy();
		}

		expect(createNetwork).not.toHaveBeenCalled();
	});

	it('accepts the boundary values VLAN 1/4094 and MTU 1280', async () => {
		for (const vlan of ['1', '4094']) {
			cleanup();
			vi.mocked(createNetwork).mockClear();
			render(CreateNetworkModal, { props: { open: true } });
			await fillTagged(vlan, '1280');

			await submit();

			await waitFor(() => expect(createNetwork).toHaveBeenCalledTimes(1));
			const payload = vi.mocked(createNetwork).mock.calls[0][0];
			expect(payload.vlan_id).toBe(Number(vlan));
			expect(payload.mtu).toBe(1280);
		}
	});

	it('requires an uplink for a tagged create', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await setValue('network-name', 'tagged-net');
		await selectValue('network-access-mode', 'tagged');
		await setValue('network-vlan-id', '100');

		await submit();

		expect(
			screen.getByText('Uplink interface is required for an access-mode network')
		).toBeTruthy();
		expect(createNetwork).not.toHaveBeenCalled();
	});

	it('requires an L2 segment when migratable is checked', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100');
		await fireEvent.click(byId('network-migratable'));

		await submit();

		expect(screen.getByText('An L2 segment is required for a migratable network')).toBeTruthy();
		expect(createNetwork).not.toHaveBeenCalled();
	});

	it('rejects CHV DHCP with migratable or an L2 segment', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100');
		await setValue('network-l2-segment', 'rack-a/leaf1');
		await selectValue('network-dhcp-mode', 'chv');

		expect(
			screen.getByText('CHV DHCP cannot be used with a migratable or L2-segment network')
		).toBeTruthy();

		await submit();
		expect(createNetwork).not.toHaveBeenCalled();
	});

	it('sends the exact BFF fields for a tagged create', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100', '9000');
		await setValue('network-l2-segment', 'rack-a/leaf1');
		await selectValue('network-dhcp-mode', 'external');
		await selectValue('network-role', 'storage');

		await submit();

		await waitFor(() => expect(createNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createNetwork).mock.calls[0][0];
		expect(payload).toEqual({
			name: 'tagged-net',
			cidr: '10.0.0.0/24',
			gateway: '10.0.0.1',
			bridge_name: 'chvbr0',
			dhcp_enabled: false,
			ipam_mode: 'internal',
			is_default: false,
			uplink_iface: 'eno1',
			dhcp_mode: 'external',
			l2_segment_id: 'rack-a/leaf1',
			mtu: 9000,
			migratable: false,
			untagged: false,
			role: 'storage',
			vlan_id: 100
		});
	});

	it('sends the exact BFF fields for an untagged create', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await setValue('network-name', 'native-net');
		await selectValue('network-access-mode', 'untagged');
		await setValue('network-uplink', 'eno1');
		await setValue('network-mtu', '1400');
		await selectValue('network-dhcp-mode', 'none');

		await submit();

		await waitFor(() => expect(createNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createNetwork).mock.calls[0][0];
		expect(payload).toEqual({
			name: 'native-net',
			cidr: '10.0.0.0/24',
			gateway: '10.0.0.1',
			bridge_name: 'chvbr0',
			dhcp_enabled: false,
			ipam_mode: 'internal',
			is_default: false,
			uplink_iface: 'eno1',
			dhcp_mode: 'none',
			mtu: 1400,
			migratable: false,
			untagged: true,
			role: 'tenant'
		});
	});

	it('disables identity fields in edit mode and sends only mutable fields', async () => {
		render(CreateNetworkModal, { props: { open: true, editMode: true, network: NETWORK } });
		await waitFor(() => expect(byId('network-name').value).toBe('tagged-net'));

		expect(byId('network-access-mode').hasAttribute('disabled')).toBe(true);
		expect(byId('network-vlan-id').hasAttribute('disabled')).toBe(true);
		expect(byId('network-uplink').hasAttribute('disabled')).toBe(true);
		expect(byId('network-l2-segment').hasAttribute('disabled')).toBe(true);
		expect(byId<HTMLSelectElement>('network-role').hasAttribute('disabled')).toBe(true);

		await setValue('network-mtu', '9000');
		await selectValue('network-dhcp-mode', 'none');
		await submit();

		await waitFor(() => expect(updateNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(updateNetwork).mock.calls[0][0];
		expect(payload).toEqual({
			network_id: 'net-tagged',
			name: 'tagged-net',
			cidr: '10.0.0.0/24',
			gateway: '10.0.0.1',
			dhcp_enabled: false,
			ipam_mode: 'internal',
			is_default: false,
			mtu: 9000,
			dhcp_mode: 'none',
			migratable: false,
			untagged: false
		});
	});

	it('allows setting a previously-null L2 segment exactly once', async () => {
		render(CreateNetworkModal, {
			props: { open: true, editMode: true, network: NETWORK_NO_SEGMENT }
		});
		await waitFor(() => expect(byId('network-name').value).toBe('no-segment-net'));

		expect(byId('network-l2-segment').value).toBe('');
		expect(byId('network-l2-segment').hasAttribute('disabled')).toBe(false);

		await setValue('network-l2-segment', 'rack-b/leaf2');
		await submit();

		await waitFor(() => expect(updateNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(updateNetwork).mock.calls[0][0];
		expect(payload).toEqual({
			network_id: 'net-no-segment',
			name: 'no-segment-net',
			cidr: '10.0.0.0/24',
			gateway: '10.0.0.1',
			dhcp_enabled: false,
			ipam_mode: 'internal',
			is_default: false,
			mtu: 1500,
			dhcp_mode: 'external',
			l2_segment_id: 'rack-b/leaf2',
			migratable: false,
			untagged: false
		});
	});

	it('sends only mutable fields for an untagged edit', async () => {
		render(CreateNetworkModal, { props: { open: true, editMode: true, network: NETWORK_NATIVE } });
		await waitFor(() => expect(byId('network-name').value).toBe('native-net'));

		expect(byId('network-uplink').value).toBe('eno1');
		expect(byId('network-l2-segment').value).toBe('');
		expect(byId('network-l2-segment').hasAttribute('disabled')).toBe(false);

		await setValue('network-name', 'native-net-renamed');
		await submit();

		await waitFor(() => expect(updateNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(updateNetwork).mock.calls[0][0];
		expect(payload).toEqual({
			network_id: 'net-native',
			name: 'native-net-renamed',
			cidr: '10.0.0.0/24',
			gateway: '10.0.0.1',
			dhcp_enabled: false,
			ipam_mode: 'internal',
			is_default: false,
			mtu: 1400,
			dhcp_mode: 'none',
			migratable: false,
			untagged: true
		});
	});

	it('populates edit mode from null/absent L2 fields with defaults', async () => {
		const sparse = {
			...NETWORK,
			network_id: 'net-sparse',
			name: 'sparse-net',
			vlan_id: 400,
			uplink_iface: 'eno7',
			l2_segment_id: undefined,
			mtu: undefined,
			dhcp_mode: null,
			role: null
		} as unknown as NetworkDetailModel;

		render(CreateNetworkModal, { props: { open: true, editMode: true, network: sparse } });
		await waitFor(() => expect(byId('network-name').value).toBe('sparse-net'));

		expect(byId('network-l2-segment').value).toBe('');
		expect(byId('network-mtu').value).toBe('1500');
		expect(byId<HTMLSelectElement>('network-dhcp-mode').value).toBe('chv');
		expect(byId<HTMLSelectElement>('network-role').value).toBe('tenant');
	});

	it('displays a BFF VLAN_INVALID error in the existing error UI', async () => {
		vi.mocked(createNetwork).mockRejectedValueOnce(
			new BFFError('vlan_id 100 is outside the valid range 1-4094', 400, 'VLAN_INVALID')
		);
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100');

		await submit();

		expect(await screen.findByText(/VLAN_INVALID/)).toBeTruthy();
		expect(screen.getByRole('alert').textContent).toContain('VLAN_INVALID');
	});

	it('displays a FEATURE_DISABLED error in the existing error UI', async () => {
		vi.mocked(createNetwork).mockRejectedValueOnce(
			new BFFError(
				'access-mode VLAN networking requires [network.vlan] enabled = true',
				403,
				'FEATURE_DISABLED'
			)
		);
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100');

		await submit();

		expect(await screen.findByText(/FEATURE_DISABLED/)).toBeTruthy();
		expect(screen.getByRole('alert').textContent).toContain('FEATURE_DISABLED');
	});

	it('keeps the form open and truthful when an accepted response has no operation reference', async () => {
		const onSuccess = vi.fn();
		vi.mocked(mutateWithRefresh).mockRejectedValueOnce(
			new Error(
				'Create network accepted for keep-open, but no operation reference was returned. Check the current state before retrying.'
			)
		);
		render(CreateNetworkModal, { props: { open: true, onSuccess } });
		await setValue('network-name', 'keep-open');

		await submit();

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('no operation reference was returned');
		expect(alert.textContent).toContain('keep-open');
		expect(alert.textContent).not.toContain('created successfully');
		expect(onSuccess).not.toHaveBeenCalled();
		expect(byId('network-name').value).toBe('keep-open');
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('wires helper and error text to the control for assistive tech', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100');

		expect(byId('network-mtu').getAttribute('aria-describedby')).toBe('network-mtu-helper');
		expect(byId('network-uplink').getAttribute('aria-describedby')).toBe('network-uplink-helper');
		expect(byId('network-l2-segment').getAttribute('aria-describedby')).toBe(
			'network-l2-segment-helper'
		);

		await setValue('network-mtu', '1279');
		await submit();

		expect(byId('network-mtu').getAttribute('aria-describedby')).toBe('network-mtu-error');
		expect(byId('network-mtu').getAttribute('aria-invalid')).toBe('true');
	});
});
