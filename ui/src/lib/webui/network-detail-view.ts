import type { ShellTone } from '#lib/shell/app-shell.ts';

export const VALID_NETWORK_TABS = [
	'summary',
	'configuration',
	'monitoring',
	'instances',
	'tasks',
	'events'
] as const;

export function buildNetworkSections(
	attachedCount: number,
	hasLastTask: boolean
): { id: string; label: string; count?: number }[] {
	return [
		{ id: 'summary', label: 'Summary' },
		{ id: 'configuration', label: 'Configuration' },
		{ id: 'monitoring', label: 'Monitoring' },
		{ id: 'instances', label: 'Instances', count: attachedCount },
		{ id: 'tasks', label: 'Tasks', count: hasLastTask ? 1 : 0 },
		{ id: 'events', label: 'Events' }
	];
}

export function networkExposureTone(exposure: string | null | undefined): ShellTone {
	const normalized = exposure?.trim().toLowerCase() ?? '';
	if (normalized === 'private') return 'healthy';
	if (normalized === 'nat') return 'warning';
	if (normalized === 'public') return 'degraded';
	return 'unknown';
}

export function networkStatusTone(status: string | null | undefined): ShellTone {
	const normalized = status?.trim().toLowerCase() ?? '';
	if (['healthy', 'ready', 'active', 'online', 'running'].includes(normalized)) return 'healthy';
	if (['warning', 'maintenance', 'starting', 'stopping', 'paused', 'nat'].includes(normalized)) {
		return 'warning';
	}
	if (['degraded', 'offline', 'public'].includes(normalized)) return 'degraded';
	if (['failed', 'error', 'critical', 'crashed'].includes(normalized)) return 'failed';
	return 'unknown';
}

/** IPAM mode is allocation mode; a missing mode is not the same as static. */
export function networkAddressingPresentation(ipamMode: string | null | undefined): {
	label: string;
	tone: ShellTone;
} {
	const normalized = ipamMode?.trim().toLowerCase() ?? '';
	if (normalized === 'internal' || normalized === 'chv') {
		return { label: 'DHCP', tone: 'healthy' };
	}
	if (normalized === 'external') {
		return { label: 'External', tone: 'warning' };
	}
	if (normalized === 'none' || normalized === 'static') {
		return { label: 'Static', tone: 'unknown' };
	}
	return { label: 'Not observed', tone: 'unknown' };
}

export function networkAccessMode(input: {
	vlan_id: number | null;
	uplink_iface: string | null;
	l2_segment_id: string | null;
	migratable: boolean;
	role: string | null;
}): { value: string; subtext?: string } {
	if (input.vlan_id != null) {
		return { value: 'Tagged VLAN', subtext: `VLAN ${input.vlan_id}` };
	}
	if (
		input.uplink_iface ||
		input.l2_segment_id ||
		input.migratable ||
		(input.role != null && input.role !== 'tenant')
	) {
		return { value: 'Untagged uplink' };
	}
	if (input.role === 'tenant') {
		return { value: 'Host-local bridge' };
	}
	return {
		value: 'Not observed',
		subtext: 'The network detail endpoint did not report enough L2 access metadata to classify this network.'
	};
}
