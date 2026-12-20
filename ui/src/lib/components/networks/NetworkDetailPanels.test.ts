import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import NetworkSummaryPanel from './NetworkSummaryPanel.svelte';
import NetworkTechnicalDetails from './NetworkTechnicalDetails.svelte';
import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';

function makeDetail(overrides: Partial<NetworkDetailModel> = {}): NetworkDetailModel {
	return {
		network_id: 'net-1',
		name: 'default-net',
		network_class: 'bridge',
		scope: 'global',
		health: '',
		exposure: 'private',
		policy: 'allow-all',
		cidr: '',
		gateway: '',
		dhcp_enabled: false,
		ipam_mode: '',
		is_default: false,
		vlan_id: null,
		uplink_iface: null,
		uplink: null,
		l2_segment_id: null,
		mtu: 1500,
		dhcp_mode: null,
		migratable: false,
		untagged: false,
		role: null,
		attached_vms: [],
		created_at: '',
		last_task: '',
		state: 'ready',
		currentTab: 'summary',
		sections: [{ id: 'summary', label: 'Summary' }],
		...overrides
	};
}

describe('NetworkDetailPanels', () => {
	afterEach(() => cleanup());

	it('keeps private exposure and missing health neutral in the summary', () => {
		render(NetworkSummaryPanel, { props: { detail: makeDetail() } });
		const summaryCard = screen.getByText('Network summary').closest('section')!;
		expect(summaryCard.querySelectorAll('.text-success')).toHaveLength(0);

		const exposureProperty = within(summaryCard)
			.getByText('Exposure', { selector: 'span' })
			.parentElement!;
		const exposureValue = within(exposureProperty).getByText('private');
		expect(exposureValue.className).not.toContain('text-success');
	});

	it('shows missing alert counts honestly in technical details', () => {
		render(NetworkTechnicalDetails, { props: { detail: makeDetail() } });
		const alertProperty = screen
			.getByText('Alert count', { selector: 'span' })
			.parentElement!;
		expect(within(alertProperty).getByText('Not available')).toBeTruthy();
		expect(
			within(alertProperty).getByText('The network detail endpoint did not report an alert count.')
		).toBeTruthy();
	});

	it('preserves explicit zero, array, and numeric alert counts', async () => {
		const { rerender } = render(NetworkTechnicalDetails, {
			props: { detail: makeDetail({ alerts: 0 }) }
		});
		let alertProperty = screen.getByText('Alert count', { selector: 'span' }).parentElement!;
		expect(within(alertProperty).getByText('0')).toBeTruthy();
		expect(within(alertProperty).getByText('No alerts reported.')).toBeTruthy();

		await rerender({ detail: makeDetail({ alerts: [] }) });
		alertProperty = screen.getByText('Alert count', { selector: 'span' }).parentElement!;
		expect(within(alertProperty).getByText('0')).toBeTruthy();
		expect(within(alertProperty).getByText('No alerts reported.')).toBeTruthy();

		await rerender({ detail: makeDetail({ alerts: 2 }) });
		alertProperty = screen.getByText('Alert count', { selector: 'span' }).parentElement!;
		expect(within(alertProperty).getByText('2')).toBeTruthy();
		expect(
			within(alertProperty).getByText('Reported by the network detail endpoint.')
		).toBeTruthy();
	});
});
