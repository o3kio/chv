import type {
	CreateNetworkInput,
	DhcpMode,
	NetworkDetailModel,
	NetworkRole,
	UpdateNetworkInput
} from '#lib/bff/types.ts';

export type AccessMode = 'bridge' | 'tagged' | 'untagged';

export interface AccessForm {
	accessMode: AccessMode;
	vlanId: string;
	uplink: string;
	mtu: string;
	dhcpMode: DhcpMode;
	l2Segment: string;
	migratable: boolean;
	untagged: boolean;
	role: NetworkRole;
}

export const EMPTY_ACCESS_FORM: AccessForm = {
	accessMode: 'bridge',
	vlanId: '',
	uplink: '',
	mtu: '1500',
	dhcpMode: 'external',
	l2Segment: '',
	migratable: false,
	untagged: false,
	role: 'tenant'
};

export interface NetworkBaseForm {
	name: string;
	bridgeName: string;
	cidr: string;
	gateway: string;
}

const NAME_REGEX = /^[a-z0-9-]+$/;
const CIDR_REGEX = /^(\d{1,3}\.){3}\d{1,3}\/\d{1,2}$/;
const IP_REGEX = /^(\d{1,3}\.){3}\d{1,3}$/;

export function validateNetworkName(value: string): string {
	if (!value.trim()) return 'Name is required';
	if (!NAME_REGEX.test(value)) {
		return 'Name must contain only lowercase letters, numbers, and hyphens';
	}
	if (value.startsWith('-') || value.endsWith('-')) {
		return 'Name cannot start or end with a hyphen';
	}
	return '';
}

export function validateBridgeName(value: string): string {
	return value.trim() ? '' : 'Bridge name is required';
}

export function validateCidr(value: string): string {
	if (!value.trim()) return 'CIDR is required';
	if (!CIDR_REGEX.test(value)) {
		return 'CIDR must be in format x.x.x.x/x (e.g., 10.0.0.0/24)';
	}
	const [ip, prefix] = value.split('/');
	if (ip.split('.').map(Number).some((o) => o < 0 || o > 255)) {
		return 'IP octets must be between 0 and 255';
	}
	const prefixNum = Number(prefix);
	if (prefixNum < 0 || prefixNum > 32) {
		return 'Prefix must be between 0 and 32';
	}
	return '';
}

export function validateGateway(value: string): string {
	if (!value.trim()) return 'Gateway IP is required';
	if (!IP_REGEX.test(value)) {
		return 'Gateway must be a valid IP address (e.g., 10.0.0.1)';
	}
	if (value.split('.').map(Number).some((o) => o < 0 || o > 255)) {
		return 'IP octets must be between 0 and 255';
	}
	return '';
}

export function isBaseFormValid(form: NetworkBaseForm): boolean {
	if (!form.name.trim() || !form.bridgeName.trim() || !form.cidr.trim() || !form.gateway.trim()) {
		return false;
	}
	if (!NAME_REGEX.test(form.name) || form.name.startsWith('-') || form.name.endsWith('-')) {
		return false;
	}
	if (!CIDR_REGEX.test(form.cidr) || !IP_REGEX.test(form.gateway)) return false;
	const [ip] = form.cidr.split('/');
	if (ip.split('.').map(Number).some((o) => o < 0 || o > 255)) return false;
	if (form.gateway.split('.').map(Number).some((o) => o < 0 || o > 255)) return false;
	return true;
}

export function inferAccessMode(
	network: Pick<
		NetworkDetailModel,
		'vlan_id' | 'uplink_iface' | 'l2_segment_id' | 'migratable' | 'role'
	>
): AccessMode {
	if (network.vlan_id != null) return 'tagged';
	if (
		network.uplink_iface ||
		network.l2_segment_id ||
		network.migratable ||
		(network.role != null && network.role !== 'tenant')
	) {
		return 'untagged';
	}
	return 'bridge';
}

export function accessFormFromNetwork(
	network: Omit<NetworkDetailModel, 'alerts'> & { alerts?: unknown }
): AccessForm {
	const accessMode = inferAccessMode(network);
	return {
		accessMode,
		vlanId: network.vlan_id != null ? String(network.vlan_id) : '',
		uplink: network.uplink_iface ?? '',
		mtu: String(network.mtu ?? 1500),
		dhcpMode: network.dhcp_mode ?? 'chv',
		l2Segment: network.l2_segment_id ?? '',
		migratable: network.migratable ?? false,
		untagged: network.untagged ?? accessMode === 'untagged',
		role: network.role ?? 'tenant'
	};
}

function parseInteger(value: string): number | undefined {
	const trimmed = value.trim();
	if (!trimmed) return undefined;
	if (!/^\d+$/.test(trimmed)) return undefined;
	const parsed = Number(trimmed);
	return Number.isSafeInteger(parsed) ? parsed : undefined;
}

export function validateVlan(value: string): string {
	const vlan = parseInteger(value);
	if (vlan === undefined) {
		return 'VLAN ID must be an integer between 1 and 4094';
	}
	if (vlan < 1 || vlan > 4094) {
		return 'VLAN ID must be between 1 and 4094';
	}
	return '';
}

export function validateUplink(value: string): string {
	return value.trim() ? '' : 'Uplink interface is required for an access-mode network';
}

export function validateMtu(value: string): string {
	if (!value.trim()) return '';
	const mtu = parseInteger(value);
	if (mtu === undefined) {
		return 'MTU must be an integer between 1280 and 9000';
	}
	if (mtu < 1280 || mtu > 9000) {
		return 'MTU must be between 1280 and 9000';
	}
	return '';
}

export function validateSegment(migratable: boolean, value: string): string {
	if (migratable && !value.trim()) {
		return 'An L2 segment is required for a migratable network';
	}
	return '';
}

/**
 * CHV dnsmasq is per-host (ADR-032 §5): a migratable network or one that
 * declares a cluster-scoped L2 segment would get a second DHCP server on the
 * same broadcast domain. The BFF refuses this with DHCP_MULTI_HOST_FORBIDDEN;
 * reject it client-side so the operator sees it before the request.
 */
export function validateDhcpCompatibility(
	dhcpMode: DhcpMode,
	migratable: boolean,
	l2Segment: string
): string {
	if (dhcpMode === 'chv' && (migratable || l2Segment.trim())) {
		return 'CHV DHCP cannot be used with a migratable or L2-segment network';
	}
	return '';
}

export function isAccessFormValid(form: AccessForm): boolean {
	if (form.accessMode === 'bridge') return true;
	if (validateMtu(form.mtu)) return false;
	if (validateUplink(form.uplink)) return false;
	if (form.accessMode === 'tagged' && validateVlan(form.vlanId)) return false;
	if (validateSegment(form.migratable, form.l2Segment)) return false;
	if (validateDhcpCompatibility(form.dhcpMode, form.migratable, form.l2Segment)) return false;
	return true;
}

export function createL2Payload(form: AccessForm): Partial<CreateNetworkInput> {
	if (form.accessMode === 'bridge') return {};
	const payload: Partial<CreateNetworkInput> = {
		uplink_iface: form.uplink.trim(),
		dhcp_mode: form.dhcpMode,
		mtu: parseInteger(form.mtu) ?? 1500,
		migratable: form.migratable,
		role: form.role,
		untagged: form.accessMode === 'untagged'
	};
	if (form.l2Segment.trim()) payload.l2_segment_id = form.l2Segment.trim();
	if (form.accessMode === 'tagged') {
		payload.vlan_id = parseInteger(form.vlanId);
	}
	return payload;
}

export function updateL2Payload(
	form: AccessForm,
	allowL2Segment = false
): Partial<UpdateNetworkInput> {
	if (form.accessMode === 'bridge') return {};
	const payload: Partial<UpdateNetworkInput> = {
		mtu: parseInteger(form.mtu) ?? 1500,
		dhcp_mode: form.dhcpMode,
		migratable: form.migratable,
		untagged: form.accessMode === 'untagged'
	};
	// The L2 segment is immutable once set, but the BFF accepts a first-time
	// NULL -> value set. Send it only when the stored row has no segment and
	// the operator actually entered one.
	if (allowL2Segment && form.l2Segment.trim()) {
		payload.l2_segment_id = form.l2Segment.trim();
	}
	return payload;
}
