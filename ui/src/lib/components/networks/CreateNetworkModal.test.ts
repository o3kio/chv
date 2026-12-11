import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import CreateNetworkModal from './CreateNetworkModal.svelte';
import { createNetwork, updateNetwork } from '#lib/bff/networks.ts';
import { BFFError } from '#lib/bff/client.ts';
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

	it('sends the exact BFF fields for a tagged create', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await fillTagged('100', '9000');
		await setValue('network-l2-segment', 'rack-a/leaf1');
		await selectValue('network-dhcp-mode', 'external');
		await selectValue('network-role', 'storage');

		await submit();

		await waitFor(() => expect(createNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createNetwork).mock.calls[0][0];
		expect(payload).toMatchObject({
			name: 'tagged-net',
			vlan_id: 100,
			uplink_iface: 'eno1',
			dhcp_mode: 'external',
			l2_segment_id: 'rack-a/leaf1',
			mtu: 9000,
			migratable: false,
			untagged: false,
			role: 'storage'
		});
		expect(payload).not.toHaveProperty('uplink');
	});

	it('omits vlan_id and sends untagged=true for an untagged create', async () => {
		render(CreateNetworkModal, { props: { open: true } });
		await setValue('network-name', 'native-net');
		await selectValue('network-access-mode', 'untagged');
		await setValue('network-uplink', 'eno1');
		await setValue('network-mtu', '1400');
		await selectValue('network-dhcp-mode', 'none');

		await submit();

		await waitFor(() => expect(createNetwork).toHaveBeenCalledTimes(1));
		const payload = vi.mocked(createNetwork).mock.calls[0][0];
		expect(payload).toMatchObject({
			name: 'native-net',
			uplink_iface: 'eno1',
			dhcp_mode: 'none',
			mtu: 1400,
			migratable: false,
			untagged: true,
			role: 'tenant'
		});
		expect(payload).not.toHaveProperty('vlan_id');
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
		expect(payload).toMatchObject({
			network_id: 'net-tagged',
			mtu: 9000,
			dhcp_mode: 'none',
			migratable: false,
			untagged: false
		});
		for (const field of ['vlan_id', 'uplink_iface', 'l2_segment_id', 'role']) {
			expect(payload).not.toHaveProperty(field);
		}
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
});
