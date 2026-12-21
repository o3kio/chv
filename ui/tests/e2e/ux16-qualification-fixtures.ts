import type { Page, Route } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { mockHypervisorSettings, waitForHydration } from './helpers';

/**
 * P4-UX16 / #1133 deterministic operator qualification fixtures.
 *
 * One reproducible dataset (120 instances, 4 hosts, mixed observed/desired/
 * failed/stale states, capabilities, client role cookies and delayed/failed
 * operations) is shared by every qualification journey. All timestamps are
 * anchored to a fixed instant and every read/mutation is intercepted via
 * Playwright routes so the qualification suite never depends on host services.
 * Role selection is client-side only: install() sets the chv_role cookie read
 * by the UI, while all mocked BFF/API responses are identical across roles and
 * do not enforce server-side authorization.
 */

export const QUAL_NOW_ISO = '2026-12-20T12:00:00.000Z';
export const QUAL_NOW_MS = Date.parse(QUAL_NOW_ISO);

export const QUALIFICATION_THEMES = ['light', 'dark'] as const;
export type QualificationTheme = (typeof QUALIFICATION_THEMES)[number];

export const QUALIFICATION_WIDTHS = [
	{ width: 1440, height: 900 },
	{ width: 1280, height: 800 },
	{ width: 1024, height: 768 },
	{ width: 390, height: 844 }
] as const;

// Only selects the client-side chv_role cookie consumed by UI gating.
// Mocked BFF/API responses are identical for every role.
export type QualificationRole = 'admin' | 'operator' | 'viewer';

export interface Ux16VmRecord {
	vm_id: string;
	name: string;
	node_id: string;
	power_state: string;
	desired_power_state: string;
	observed_power_state: string | null;
	power_state_source: 'observed' | 'desired' | 'authority' | 'unknown';
	health: string;
	cpu: string;
	memory: string;
	volume_count: number;
	nic_count: number;
	last_task: string;
	alerts: number;
}

export interface Ux16NodeRecord {
	node_id: string;
	name: string;
	cluster: string;
	state: string;
	health: string;
	cpu: string;
	memory: string;
	storage: string;
	network: string;
	version: string;
	maintenance: boolean;
	active_tasks: number;
	alerts: number;
	hypervisor_capabilities: string[];
	schedulable: boolean;
	placement: {
		schedulable: boolean;
		derived_health: string;
		evidence_age_seconds: number | null;
		inventory_age_seconds: number | null;
		cpu_threads: number;
		memory_bytes: number;
		cpu_committed: number;
		memory_committed: number;
		cpu_free: number;
		memory_free: number;
		storage_classes: string[];
		network_capabilities: string[];
		labels: Record<string, string>;
	};
}

export interface Ux16TaskRecord {
	task_id: string;
	status: string;
	operation: string;
	resource_kind: string;
	resource_id: string;
	resource_name: string;
	actor: string;
	started_unix_ms: number;
	finished_unix_ms?: number;
	summary?: string;
	failure_summary?: string;
	error_code: string | null;
	error_message: string | null;
	related_events?: Array<{
		event_id: string;
		type: string;
		severity: string;
		message: string;
		occurred_unix_ms: number;
	}>;
}

export interface QualificationState {
	offline: boolean;
	vms: Ux16VmRecord[];
	nodes: Ux16NodeRecord[];
	tasks: Ux16TaskRecord[];
	mutateRequests: Array<Record<string, unknown>>;
	createRequests: Array<Record<string, unknown>>;
	deleteRequests: Array<Record<string, unknown>>;
	taskRequests: Array<Record<string, unknown>>;
	driftRequests: Array<Record<string, unknown>>;
	readRequests: Array<{ method: string; path: string }>;
	networkMutations: Array<{ method: string; path: string }>;
	createGate: Promise<void> | null;
	taskCounts: Map<string, number>;
	mutateGates: Map<string, Promise<void>>;
	mutateFailures: Map<string, { status: number; body: Record<string, unknown>; once?: boolean }>;
}

const pad3 = (value: number) => String(value).padStart(3, '0');

function memoryGiB(n: number): number {
	return 2 + (n % 4) * 2;
}

function buildVms(): Ux16VmRecord[] {
	return Array.from({ length: 120 }, (_, index) => {
		const n = index + 1;
		const vmId = `vm-${pad3(n)}`;
		if (n === 63) {
			return {
				vm_id: vmId,
				name: 'ledger-worker-063',
				node_id: 'node-3',
				power_state: 'Running',
				desired_power_state: 'Running',
				observed_power_state: null,
				power_state_source: 'desired',
				health: '',
				cpu: String(1 + (n % 4)),
				memory: `${memoryGiB(n)} GiB`,
				volume_count: 1,
				nic_count: 1,
				last_task: 'pending-observation',
				alerts: 0
			};
		}

		const name = n === 47 ? 'checkout-api-047' : n === 120 ? 'inventory-sync-120' : `service-${pad3(n)}`;
		const nodeId = n === 47 || n % 3 === 0 ? 'node-2' : n % 10 === 0 ? 'node-3' : 'node-1';
		let observed: string;
		let desired: string;
		let health = 'healthy';
		let source: Ux16VmRecord['power_state_source'] = 'observed';
		let lastTask = 'created';

		if (n % 11 === 0) {
			observed = 'failed';
			desired = 'running';
			health = 'degraded';
			lastTask = 'start-failed';
		} else if (n % 5 === 0) {
			observed = 'stopped';
			desired = 'stopped';
			lastTask = 'stopped';
		} else {
			observed = 'running';
			desired = 'running';
			if (n % 13 === 0) health = 'degraded';
			if (n === 47) {
				// explicit runtime failure scenario, still observed running
				lastTask = 'task-failed-047';
				health = 'healthy';
			}
		}

		if (n === 47) {
			desired = 'running';
			observed = 'running';
			source = 'observed';
		}

		return {
			vm_id: vmId,
			name,
			node_id: nodeId,
			power_state: observed,
			desired_power_state: desired,
			observed_power_state: nodeId === 'node-3' || n === 63 ? null : observed,
			power_state_source: nodeId === 'node-3' ? 'desired' : source,
			health: nodeId === 'node-3' ? '' : health,
			cpu: String(1 + (n % 4)),
			memory: `${memoryGiB(n)} GiB`,
			volume_count: 1 + (n % 3),
			nic_count: 1 + (n % 2),
			last_task: lastTask,
			alerts: n === 47 || n % 17 === 0 ? 1 : 0
		};
	});
}

export const QUAL_VMS = buildVms();

function committedFor(nodeId: string, vms: Ux16VmRecord[]) {
	const assigned = vms.filter((vm) => vm.node_id === nodeId);
	const cpu = assigned.reduce((sum, vm) => sum + Number(vm.cpu), 0);
	const memory = assigned.reduce((sum, vm) => sum + memoryGiB(Number(vm.vm_id.slice(3))), 0) * 1024 ** 3;
	return { cpu, memory };
}

type NodeOverrides = Omit<Partial<Ux16NodeRecord>, 'placement'> & {
	placement?: Partial<Ux16NodeRecord['placement']>;
};

function buildNode(
	nodeId: string,
	name: string,
	state: string,
	health: string,
	overrides: NodeOverrides = {}
): Ux16NodeRecord {
	const { placement: placementOverrides, ...nodeOverrides } = overrides;
	const threads = placementOverrides?.cpu_threads ?? 256;
	const memoryBytes = placementOverrides?.memory_bytes ?? 1024 * 1024 ** 3;
	const committed = committedFor(nodeId, QUAL_VMS);
	const committedCpu = placementOverrides?.cpu_committed ?? committed.cpu;
	const committedMemory = placementOverrides?.memory_committed ?? committed.memory;
	return {
		node_id: nodeId,
		name,
		cluster: 'default',
		state,
		health,
		cpu: String(threads),
		memory: `${memoryBytes / 1024 ** 3} GiB`,
		storage: '20 TiB',
		network: '25 Gbps',
		version: 'v0.4.0-rc.23',
		maintenance: false,
		active_tasks: 0,
		alerts: state === 'TenantReady' ? 0 : 1,
		hypervisor_capabilities: ['kvm', 'vsock'],
		schedulable: placementOverrides?.schedulable ?? true,
		...nodeOverrides,
		placement: {
			schedulable: placementOverrides?.schedulable ?? true,
			derived_health: placementOverrides?.derived_health ?? health,
			evidence_age_seconds:
				placementOverrides?.evidence_age_seconds === undefined
					? 0
					: placementOverrides.evidence_age_seconds,
			inventory_age_seconds:
				placementOverrides?.inventory_age_seconds === undefined
					? 0
					: placementOverrides.inventory_age_seconds,
			cpu_threads: threads,
			memory_bytes: memoryBytes,
			cpu_committed: committedCpu,
			memory_committed: committedMemory,
			cpu_free: placementOverrides?.cpu_free ?? Math.max(0, threads - committedCpu),
			memory_free: placementOverrides?.memory_free ?? Math.max(0, memoryBytes - committedMemory),
			storage_classes: placementOverrides?.storage_classes ?? ['local', 'ceph'],
			network_capabilities: placementOverrides?.network_capabilities ?? ['bridge', 'vlan-uplink:eth0'],
			labels: placementOverrides?.labels ?? { zone: 'qual-a' }
		}
	};
}

export const QUAL_NODES: Ux16NodeRecord[] = [
	buildNode('node-1', 'hv-01', 'TenantReady', 'healthy', {
		hypervisor_capabilities: ['kvm', 'vsock', 'iommu'],
		placement: {
			cpu_threads: 256,
			memory_bytes: 1024 * 1024 ** 3,
			storage_classes: ['local', 'ceph', 'nfs'],
			network_capabilities: ['bridge', 'vlan-uplink:eth0', 'sriov']
		}
	}),
	buildNode('node-2', 'hv-02', 'TenantReady', 'healthy', {
		hypervisor_capabilities: ['kvm', 'vsock', 'iommu'],
		placement: {
			cpu_threads: 256,
			memory_bytes: 1024 * 1024 ** 3,
			storage_classes: ['local', 'ceph', 'nvme'],
			network_capabilities: ['bridge', 'vlan-uplink:eth0', 'sriov']
		}
	}),
	buildNode('node-3', 'hv-stale', 'TenantReady', 'healthy', {
		hypervisor_capabilities: ['kvm'],
		placement: {
			schedulable: false,
			derived_health: 'healthy',
			evidence_age_seconds: 120,
			inventory_age_seconds: 10,
			cpu_threads: 128,
			memory_bytes: 512 * 1024 ** 3,
			storage_classes: ['local', 'ceph'],
			network_capabilities: ['bridge', 'vlan-uplink:eth0']
		}
	}),
	buildNode('node-4', 'hv-unknown', 'Unknown', 'unknown', {
		hypervisor_capabilities: [],
		schedulable: false,
		placement: {
			schedulable: false,
			derived_health: 'unknown',
			evidence_age_seconds: null,
			inventory_age_seconds: null,
			cpu_threads: 64,
			memory_bytes: 256 * 1024 ** 3,
			cpu_committed: 0,
			memory_committed: 0,
			cpu_free: 0,
			memory_free: 0,
			storage_classes: [],
			network_capabilities: []
		}
	})
];

export const QUAL_FAILED_TASK: Ux16TaskRecord = {
	task_id: 'task-failed-047',
	status: 'Failed',
	operation: 'StartVM',
	resource_kind: 'vm',
	resource_id: 'vm-047',
	resource_name: 'checkout-api-047',
	actor: 'operator-oncall',
	started_unix_ms: QUAL_NOW_MS - 300_000,
	finished_unix_ms: QUAL_NOW_MS - 295_800,
	summary: 'Start instance checkout-api-047',
	failure_summary: 'Start failed: placement rejected',
	error_code: 'PLACEMENT_FAILED',
	error_message:
		'Placement rejected: no schedulable host has 8 GiB free memory. Desired running, observed stopped.\n' +
		'Retry after freeing capacity or pinning a host.\n' +
		'password=qual-password-secret-047\n' +
		'Authorization: Bearer qual-bearer-secret-047\n' +
		'CHV_SESSION_TOKEN=qual-session-secret-047\n' +
		'PATH=/usr/local/sbin:/usr/local/bin:/usr/bin',
	related_events: Array.from({ length: 7 }, (_, index) => ({
		event_id: `task-event-047-${index + 1}`,
		type: index === 0 ? 'task.accepted' : 'task.progress',
		severity: index === 6 ? 'error' : 'info',
		message:
			index === 0
				? 'Task accepted by control plane password=qual-event-secret-047'
				: index === 6
					? 'Placement rejected by scheduler'
					: `Placement evaluation step ${index + 1} completed`,
		occurred_unix_ms: QUAL_NOW_MS - 300_000 + index * 600
	}))
};

export const QUAL_ACTIVE_TASK: Ux16TaskRecord = {
	task_id: 'task-active-098',
	status: 'Running',
	operation: 'MigrateVM',
	resource_kind: 'vm',
	resource_id: 'vm-098',
	resource_name: 'service-098',
	actor: 'operator-oncall',
	started_unix_ms: QUAL_NOW_MS - 15_000,
	summary: 'Migrate instance service-098',
	error_code: null,
	error_message: null,
	related_events: []
};

const QUAL_SUCCEEDED_TASK: Ux16TaskRecord = {
	task_id: 'task-succeeded-045',
	status: 'Succeeded',
	operation: 'StopVM',
	resource_kind: 'vm',
	resource_id: 'vm-045',
	resource_name: 'service-045',
	actor: 'operator-oncall',
	started_unix_ms: QUAL_NOW_MS - 600_000,
	finished_unix_ms: QUAL_NOW_MS - 595_000,
	summary: 'Stop instance service-045',
	error_code: null,
	error_message: null,
	related_events: []
};

export const QUAL_TASKS: Ux16TaskRecord[] = [
	QUAL_ACTIVE_TASK,
	QUAL_FAILED_TASK,
	QUAL_SUCCEEDED_TASK
];

const QUAL_IMAGES = {
	items: [
		{
			image_id: 'img-ubuntu-2404',
			name: 'ubuntu-24.04',
			os: 'Linux',
			version: '24.04',
			status: 'ready',
			size: '2 GiB'
		},
		{
			image_id: 'img-debian-12',
			name: 'debian-12',
			os: 'Linux',
			version: '12',
			status: 'ready',
			size: '1 GiB'
		},
		{
			image_id: 'img-pending-01',
			name: 'rocky-9-import',
			os: 'Linux',
			version: '9',
			status: 'importing',
			size: '1.5 GiB'
		}
	],
	page: { page: 1, page_size: 50, total_items: 3 },
	filters: { applied: {} }
};

const QUAL_NETWORKS = {
	items: [
		{
			network_id: 'net-1',
			name: 'default-net',
			network_class: 'bridge',
			scope: 'global',
			health: 'healthy',
			exposure: 'private',
			attached_vms: 47,
			policy: 'allow-all',
			dhcp_enabled: true,
			ipam_mode: 'internal',
			is_default: true,
			cidr: '10.20.0.0/24',
			gateway: '10.20.0.1',
			migratable: true,
			role: 'tenant'
		},
		{
			network_id: 'net-2',
			name: 'tenant-backend',
			network_class: 'bridge',
			scope: 'global',
			health: 'healthy',
			exposure: 'private',
			attached_vms: 12,
			policy: 'allow-all',
			dhcp_enabled: true,
			ipam_mode: 'internal',
			is_default: false,
			cidr: '10.30.0.0/24',
			gateway: '10.30.0.1',
			migratable: true,
			role: 'tenant'
		},
		{
			network_id: 'net-3',
			name: 'lab-public',
			network_class: 'bridge',
			scope: 'global',
			health: 'degraded',
			exposure: 'public',
			attached_vms: 0,
			policy: 'restricted',
			dhcp_enabled: false,
			ipam_mode: 'static',
			is_default: false,
			cidr: '192.0.2.0/24',
			gateway: null,
			uplink_iface: 'eth1',
			migratable: false,
			role: 'lab'
		}
	],
	page: { page: 1, page_size: 50, total_items: 3 },
	filters: { applied: {} }
};

const QUAL_VOLUMES = {
	items: [
		{
			volume_id: 'vol-047-root',
			name: 'checkout-root',
			node_id: 'node-2',
			health: 'healthy',
			size: '80 GiB',
			status: 'Attached',
			attached_vm_id: 'vm-047',
			attached_vm_name: 'checkout-api-047',
			device_name: 'vda',
			storage_class: 'ceph',
			volume_kind: 'localdisk',
			read_only: false,
			desired_generation: 3
		},
		{
			volume_id: 'vol-047-data',
			name: 'checkout-data',
			node_id: 'node-2',
			health: 'healthy',
			size: '200 GiB',
			status: 'Attached',
			attached_vm_id: 'vm-047',
			attached_vm_name: 'checkout-api-047',
			device_name: 'vdb',
			storage_class: 'ceph',
			volume_kind: 'localdisk',
			read_only: false,
			desired_generation: 3
		}
	],
	page: { page: 1, page_size: 50, total_items: 2 },
	filters: { applied: {} }
};

const QUAL_ARCHITECTURE = {
	id: 'arch-qual',
	name: 'checkout-platform',
	display_name: 'Checkout platform baseline',
	description: 'Applied baseline for the checkout tier used by operator qualification.',
	environment: 'production',
	status: 'applied',
	owner_user_id: 'operator-oncall',
	last_validation_status: 'passed',
	last_fleet_check_status: 'passed',
	version_number: 7,
	created_at: '2026-12-10T09:00:00.000Z',
	updated_at: '2026-12-19T15:30:00.000Z',
	archived_at: null
};

const QUAL_DRIFT_INITIAL = {
	drift_report_id: 'drift-qual-1',
	status: 'drifted',
	findings: [
		{
			code: 'DRIFT_NETWORK_CHANGED',
			path: 'networks[1].vlan_id',
			resource_ref: 'network:tenant-backend',
			field: 'vlan_id',
			expected: '120',
			actual: '121',
			message: 'VLAN id changed from 120 to 121 on tenant-backend.'
		},
		{
			code: 'DRIFT_CAPACITY_CHANGED',
			path: 'nodes[1].cpu_cores',
			resource_ref: 'host:hv-02',
			field: 'cpu_cores',
			expected: 256,
			actual: 192,
			message: 'host hv-02 cpu_cores reduced from 256 to 192.'
		}
	],
	summary: {
		total: 2,
		by_type: { DRIFT_NETWORK_CHANGED: 1, DRIFT_CAPACITY_CHANGED: 1 }
	},
	baseline_version_id: 'ver-7',
	computed_at: '2026-12-20T11:58:00.000Z',
	cache_hit: false,
	error_message: null
};

const QUAL_DRIFT_REFRESHED = {
	...QUAL_DRIFT_INITIAL,
	drift_report_id: 'drift-qual-2',
	computed_at: '2026-12-20T11:59:00.000Z'
};

function activeStatus(status: string): boolean {
	return ['pending', 'accepted', 'running', 'retrypending', 'awaitingoperatorinput', 'queued'].includes(
		status.trim().toLowerCase()
	);
}

function buildOverview(vms: Ux16VmRecord[], nodes: Ux16NodeRecord[], tasks: Ux16TaskRecord[]) {
	const desiredRunning = vms.filter(
		(vm) => vm.desired_power_state.trim().toLowerCase() === 'running'
	).length;
	const observedRunning = vms.filter(
		(vm) => vm.observed_power_state?.trim().toLowerCase() === 'running'
	).length;
	const observedKnown = vms.filter((vm) => vm.observed_power_state !== null).length;
	const observedUnknown = vms.length - observedKnown;
	return {
		clusters_total: 1,
		clusters_healthy: 1,
		clusters_degraded: 0,
		nodes_total: nodes.length,
		nodes_degraded: nodes.filter(
			(node) =>
				node.health.toLowerCase() !== 'healthy' ||
				node.placement.evidence_age_seconds === null ||
				node.placement.evidence_age_seconds > 60
		).length,
		vms_running: observedRunning,
		vms_desired_running: desiredRunning,
		vms_observed_running: observedRunning,
		vms_observed_known: observedKnown,
		vms_observed_unknown: observedUnknown,
		vms_total: vms.length,
		active_tasks: tasks.filter((task) => activeStatus(task.status)).length,
		unresolved_alerts: vms.filter((vm) => vm.alerts > 0).length,
		maintenance_nodes: nodes.filter((node) => node.maintenance).length,
		capacity_hotspots: 0,
		alerts: [],
		recent_tasks: tasks.slice(0, 3).map((task) => ({ ...task }))
	};
}

function buildVmDetail(vm: Ux16VmRecord) {
	const base = {
		vm_id: vm.vm_id,
		name: vm.name,
		node_id: vm.node_id,
		power_state: vm.power_state,
		desired_power_state: vm.desired_power_state,
		observed_power_state: vm.observed_power_state,
		power_state_source: vm.power_state_source,
		health: vm.health,
		cpu: vm.cpu,
		memory: vm.memory,
		snapshot_count: 0,
		attached_volumes: [] as Array<Record<string, unknown>>,
		attached_nics: [] as Array<Record<string, unknown>>,
		recent_tasks: [] as Array<Record<string, unknown>>
	};

	if (vm.vm_id === 'vm-047') {
		return {
			summary: {
				...base,
				snapshot_count: 2,
				attached_volumes: [
					{
						volume_id: 'vol-047-root',
						name: 'checkout-root',
						size: '80 GiB',
						device_name: 'vda',
						read_only: false,
						health: 'healthy'
					},
					{
						volume_id: 'vol-047-data',
						name: 'checkout-data',
						size: '200 GiB',
						device_name: 'vdb',
						read_only: false,
						health: 'healthy'
					}
				],
				attached_nics: [
					{
						nic_id: 'nic-047-a',
						network_id: 'net-1',
						network_name: 'default-net',
						mac_address: '52:54:00:47:00:01',
						ip_address: '10.20.0.47',
						nic_model: 'virtio',
						addressing_mode: 'internal'
					},
					{
						nic_id: 'nic-047-b',
						network_id: 'net-2',
						network_name: 'tenant-backend',
						mac_address: '52:54:00:47:00:02',
						ip_address: '10.30.0.47',
						nic_model: 'virtio',
						addressing_mode: 'static'
					}
				],
				recent_tasks: [
					{
						task_id: QUAL_FAILED_TASK.task_id,
						status: QUAL_FAILED_TASK.status,
						summary: QUAL_FAILED_TASK.summary,
						operation: QUAL_FAILED_TASK.operation,
						started_unix_ms: QUAL_FAILED_TASK.started_unix_ms,
						error_code: QUAL_FAILED_TASK.error_code,
						error_message: QUAL_FAILED_TASK.error_message
					}
				]
			}
		};
	}

	if (vm.vm_id === 'vm-063') {
		return { summary: { ...base } };
	}

	return { summary: { ...base } };
}

function buildNodeDetail(node: Ux16NodeRecord, vms: Ux16VmRecord[], tasks: Ux16TaskRecord[]) {
	const hosted = vms.filter((vm) => vm.node_id === node.node_id);
	return {
		state: 'ready',
		summary: {
			node_id: node.node_id,
			name: node.name,
			cluster: node.cluster,
			state: node.state,
			health: node.health,
			version: node.version,
			cpu: node.cpu,
			memory: node.memory,
			storage: node.storage,
			network: node.network,
			maintenance: node.maintenance,
			scheduling: node.schedulable,
			uptime: '42d',
			last_checkin: QUAL_NOW_ISO,
			hypervisor_capabilities: node.hypervisor_capabilities,
			placement: node.placement
		},
		sections: [
			{ id: 'summary', label: 'Summary' },
			{ id: 'vms', label: 'Instances', count: hosted.length },
			{ id: 'tasks', label: 'Tasks', count: 0 },
			{ id: 'configuration', label: 'Configuration' }
		],
		hostedVms: hosted.map((vm) => ({ ...vm })),
		recentTasks: tasks.slice(0, 2).map((task) => ({ ...task })),
		configuration: [
			{ label: 'Host ID', value: node.node_id },
			{ label: 'Version', value: node.version },
			{ label: 'CPU capacity', value: node.cpu },
			{ label: 'Memory capacity', value: node.memory },
			{ label: 'Storage backend', value: 'ceph' }
		]
	};
}

function filterList<T extends Record<string, unknown>>(
	items: T[],
	request: {
		page?: number;
		page_size?: number;
		filters?: Record<string, string>;
		sort?: { field: string; direction: 'asc' | 'desc' };
	},
	predicate: (item: T, filters: Record<string, string>) => boolean
) {
	const filters = request.filters ?? {};
	const filtered = items.filter((item) => predicate(item, filters));
	const sort = request.sort?.field ? request.sort : { field: 'vm_id', direction: 'asc' as const };
	const sorted = [...filtered].sort((a, b) => {
		const left = String((a as Record<string, unknown>)[sort.field] ?? '');
		const right = String((b as Record<string, unknown>)[sort.field] ?? '');
		const cmp = left.localeCompare(right, undefined, { numeric: true });
		return sort.direction === 'desc' ? -cmp : cmp;
	});
	const page = Math.max(1, Math.trunc(Number(request.page) || 1));
	const pageSize = Math.max(1, Math.min(200, Math.trunc(Number(request.page_size) || 50)));
	const totalItems = sorted.length;
	const totalPages = Math.max(1, Math.ceil(totalItems / pageSize));
	const start = (page - 1) * pageSize;
	return {
		items: sorted.slice(start, start + pageSize),
		page: { page, page_size: pageSize, total_items: totalItems, total_pages: totalPages },
		filters: { applied: filters },
		sort
	};
}

async function json(route: Route, status: number, body: unknown) {
	await route.fulfill({
		status,
		contentType: 'application/json',
		body: JSON.stringify(body)
	});
}

function isMutationRequest(method: string, pathname: string): boolean {
	const upper = method.toUpperCase();
	const readOnlyPosts = new Set([
		'/v1/overview',
		'/v1/nodes',
		'/v1/nodes/get',
		'/v1/vms',
		'/v1/vms/get',
		'/v1/tasks',
		'/v1/tasks/get',
		'/v1/images',
		'/v1/networks',
		'/v1/networks/get',
		'/v1/volumes',
		'/v1/volumes/get',
		'/v1/architectures/list',
		'/v1/architectures/get',
		'/v1/architectures/drift',
		'/v1/monitoring/alerts',
		'/v1/monitoring/health',
		'/v1/monitoring/catalog',
		'/v1/monitoring/history',
		'/v1/monitoring/current',
		'/v1/monitoring/checks',
		'/v1/monitoring/overview'
	]);
	if (upper === 'GET' || upper === 'HEAD' || upper === 'OPTIONS') return false;
	if (readOnlyPosts.has(pathname)) return false;
	return pathname.startsWith('/v1/');
}

export function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((res) => {
		resolve = res;
	});
	return { promise, resolve };
}

export interface QualificationFixture {
	state: QualificationState;
	install(page: Page, options?: QualificationInstallOptions): Promise<void>;
}

export interface QualificationInstallOptions {
	role?: QualificationRole;
	theme?: QualificationTheme;
	expandTray?: boolean;
	viewport?: { width: number; height: number };
	fixedTime?: boolean;
}

export function createQualificationFixture(): QualificationFixture {
	const tasks = QUAL_TASKS.map((task) => ({ ...task }));
	const state: QualificationState = {
		offline: false,
		vms: QUAL_VMS.map((vm) => ({ ...vm })),
		nodes: QUAL_NODES.map((node) => ({ ...node, placement: { ...node.placement } })),
		tasks,
		mutateRequests: [],
		createRequests: [],
		deleteRequests: [],
		taskRequests: [],
		driftRequests: [],
		readRequests: [],
		networkMutations: [],
		createGate: null,
		taskCounts: new Map(),
		mutateGates: new Map(),
		mutateFailures: new Map()
	};

	const fixture: QualificationFixture = {
		state,
		async install(page, options = {}) {
			const role = options.role ?? 'admin';
			const theme = options.theme;
			const expandTray = options.expandTray ?? false;
			if (options.viewport) await page.setViewportSize(options.viewport);
			if (options.fixedTime !== false) {
				await page.clock.setFixedTime(new Date(QUAL_NOW_MS));
			}

			await page.context().addCookies([
				{
					name: 'chv_logged_in',
					value: '1',
					domain: 'localhost',
					path: '/',
					sameSite: 'Strict'
				},
				{
					name: 'chv_role',
					value: role,
					domain: 'localhost',
					path: '/',
					sameSite: 'Strict'
				}
			]);

			await page.addInitScript(
				({ seedTheme, seedTray }) => {
					try {
						if (seedTheme && !window.localStorage.getItem('chv-theme')) {
							window.localStorage.setItem('chv-theme', seedTheme);
						}
						if (seedTray) window.localStorage.setItem('chv-task-tray-collapsed', '0');
					} catch {
						// storage unavailable: fixture still works without seeded preference
					}

					const storageKey = '__ux16_metrics';
					type MetricState = {
						clicks: number;
						keydowns: number;
						activations: number;
						keyActivations: number;
						navigations: string[];
					};
					const freshState = (): MetricState => ({
						clicks: 0,
						keydowns: 0,
						activations: 0,
						keyActivations: 0,
						navigations: []
					});
					let state: MetricState = freshState();
					try {
						const persisted = window.sessionStorage.getItem(storageKey);
						if (persisted) {
							const parsed = JSON.parse(persisted) as Partial<MetricState>;
							state = {
								clicks: Number(parsed.clicks) || 0,
								keydowns: Number(parsed.keydowns) || 0,
								activations: Number(parsed.activations) || 0,
								keyActivations: Number(parsed.keyActivations) || 0,
								navigations: Array.isArray(parsed.navigations)
									? parsed.navigations.map(String)
									: []
							};
						}
					} catch {
						state = freshState();
					}
					const persistState = () => {
						try {
							window.sessionStorage.setItem(storageKey, JSON.stringify(state));
						} catch {
							// storage unavailable: in-page counters still work for this load
						}
					};
					const currentEntry = window.location.pathname + window.location.search;
					if (state.navigations[state.navigations.length - 1] !== currentEntry) {
						state.navigations.push(currentEntry);
					}
					(window as unknown as { __ux16?: MetricState }).__ux16 = state;
					persistState();

					const interactiveSelector =
						'button, a, input, select, textarea, summary, [role="option"], [role="menuitem"], [role="tab"], [role="checkbox"], [role="button"]';

					document.addEventListener(
						'click',
						(event) => {
							state.clicks += 1;
							const target = event.target as Element | null;
							if (target?.closest?.(interactiveSelector)) state.activations += 1;
							persistState();
						},
						true
					);

					document.addEventListener(
						'keydown',
						(event) => {
							state.keydowns += 1;
							if (event.key === 'Enter' || event.key === ' ' || event.key === 'Escape') {
								state.keyActivations += 1;
								const target = event.target as Element | null;
								if (target?.closest?.(interactiveSelector) || event.key === 'Escape') {
									state.activations += 1;
								}
							}
							persistState();
						},
						true
					);

					const recordNavigation = (url: string | URL | null | undefined) => {
						if (!url) return;
						try {
							const parsed = new URL(url, window.location.href);
							const next = parsed.pathname + parsed.search;
							if (state.navigations[state.navigations.length - 1] !== next) {
								state.navigations.push(next);
							}
							persistState();
						} catch {
							// ignore malformed history entries
						}
					};
					const originalPush = history.pushState.bind(history);
					history.pushState = function (...args: Parameters<History['pushState']>) {
						const result = originalPush(...args);
						recordNavigation(args[2]);
						return result;
					};
					const originalReplace = history.replaceState.bind(history);
					history.replaceState = function (...args: Parameters<History['replaceState']>) {
						const result = originalReplace(...args);
						recordNavigation(args[2]);
						return result;
					};
					window.addEventListener('popstate', () => {
						recordNavigation(window.location.href);
					});
				},
				{ seedTheme: theme ?? null, seedTray: expandTray }
			);

			await page.addInitScript(() => {
				const streamWindow = window as unknown as {
					__ux16Stream?: { controllers: unknown[]; fetchCount: number };
				};
				streamWindow.__ux16Stream = { controllers: [], fetchCount: 0 };
				const originalFetch = window.fetch.bind(window);
				window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
					const url =
						typeof input === 'string'
							? input
							: input instanceof URL
								? input.toString()
								: input.url;
					if (url.includes('/v1/tasks/stream')) {
						streamWindow.__ux16Stream!.fetchCount += 1;
						const stream = new ReadableStream({
							start(controller) {
								streamWindow.__ux16Stream!.controllers.push(controller);
								init?.signal?.addEventListener('abort', () => {
									try {
										controller.error(new DOMException('Aborted', 'AbortError'));
									} catch {
										// already closed
									}
								});
							}
						});
						return new Response(stream, {
							status: 200,
							headers: { 'Content-Type': 'text/event-stream' }
						});
					}
					return originalFetch(input, init);
				};
			});

			page.on('request', (request) => {
				const method = request.method().toUpperCase();
				const pathname = new URL(request.url()).pathname;
				if (pathname.startsWith('/v1/')) {
					state.readRequests.push({ method, path: pathname });
					if (isMutationRequest(method, pathname)) {
						state.networkMutations.push({ method, path: pathname });
					}
				}
			});

			const overview = buildOverview(state.vms, state.nodes, state.tasks);

			await page.route(/\/v1\/overview$/, async (route) => {
				if (state.offline) {
					await json(route, 503, { message: 'qualification fixture offline' });
					return;
				}
				await json(route, 200, overview);
			});

			await page.route(/\/v1\/monitoring\/alerts$/, (route) =>
				json(route, 200, { incidents: [], total: 0 })
			);
			await page.route(/\/v1\/monitoring\/health$/, (route) =>
				json(route, 200, {
					schema_version: 1,
					available: true,
					degraded_reason: null,
					last_ingest_at_ms: null,
					last_maintenance_at_ms: null,
					accepted_batches: 0,
					duplicate_batches: 0,
					rejected_batches: 0,
					unavailable_batches: 0,
					headroom_bytes: null,
					headroom_probe_failed: false,
					raw_samples: 0,
					generated_at_ms: QUAL_NOW_MS
				})
			);
			await page.route(/\/v1\/monitoring\/catalog$/, (route) =>
				json(route, 200, {
					schema_version: 1,
					metrics: [],
					qualities: ['valid', 'insufficient_samples', 'unsupported', 'unavailable', 'invalid', 'stale'],
					series_reasons: ['unsupported', 'not_collected', 'no_history', 'stale']
				})
			);
			await page.route(/\/v1\/monitoring\/history$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				await json(route, 200, {
					schema_version: 1,
					target_kind: body.target_kind ?? 'vm',
					target_id: body.target_id ?? '',
					series: [],
					generated_at_ms: QUAL_NOW_MS,
					truncated: false
				});
			});
			await page.route(/\/v1\/monitoring\/current$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				await json(route, 200, {
					schema_version: 1,
					target_kind: body.target_kind ?? 'vm',
					target_id: body.target_id ?? '',
					samples: [],
					generated_at_ms: QUAL_NOW_MS
				});
			});
			await page.route(/\/v1\/monitoring\/checks$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				await json(route, 200, {
					schema_version: 1,
					target_kind: body.target_kind ?? 'vm',
					target_id: body.target_id ?? '',
					checks: [],
					generated_at_ms: QUAL_NOW_MS
				});
			});
			await page.route(/\/v1\/monitoring\/overview$/, (route) =>
				json(route, 200, {
					schema_version: 1,
					target_kind: 'node',
					targets: [],
					generated_at_ms: QUAL_NOW_MS
				})
			);

			await page.route(/\/v1\/nodes$/, async (route) => {
				if (state.offline) {
					await json(route, 503, { message: 'qualification fixture offline' });
					return;
				}
				const request = (route.request().postDataJSON() ?? {}) as {
					page?: number;
					page_size?: number;
					filters?: Record<string, string>;
					sort?: { field: string; direction: 'asc' | 'desc' };
				};
				await json(
					route,
					200,
					filterList(
						state.nodes as unknown as Array<Record<string, unknown>>,
						request,
						(item, filters) => {
							const query = filters.query?.trim().toLowerCase();
							if (!query) return true;
							return [String(item.node_id ?? ''), String(item.name ?? '')].some((value) =>
								value.toLowerCase().includes(query)
							);
						}
					)
				);
			});

			await page.route(/\/v1\/nodes\/get$/, async (route) => {
				if (state.offline) {
					await json(route, 503, { message: 'qualification fixture offline' });
					return;
				}
				const body = (route.request().postDataJSON() ?? {}) as { node_id?: string };
				const node = state.nodes.find((item) => item.node_id === body.node_id);
				if (!node) {
					await json(route, 404, { message: 'node not found', code: 'NOT_FOUND' });
					return;
				}
				await json(route, 200, buildNodeDetail(node, state.vms, state.tasks));
			});

			await page.route(/\/v1\/vms$/, async (route) => {
				if (state.offline) {
					await json(route, 503, { message: 'qualification fixture offline' });
					return;
				}
				const request = (route.request().postDataJSON() ?? {}) as {
					page?: number;
					page_size?: number;
					filters?: Record<string, string>;
					sort?: { field: string; direction: 'asc' | 'desc' };
				};
				await json(
					route,
					200,
					filterList(
						state.vms as unknown as Array<Record<string, unknown>>,
						request,
						(record, filters) => {
							const query = filters.query?.trim().toLowerCase();
							if (query) {
								const matches = [record.vm_id, record.name, record.node_id].some((value) =>
									String(value ?? '')
										.toLowerCase()
										.includes(query)
								);
								if (!matches) return false;
							}
							const powerState = filters.powerState?.trim().toLowerCase();
							if (powerState) {
								const wanted = powerState === 'crashed' ? 'failed' : powerState;
								if (String(record.power_state ?? '').toLowerCase() !== wanted) return false;
							}
							const health = filters.health?.trim().toLowerCase();
							if (health && String(record.health ?? '').toLowerCase() !== health) return false;
							const nodeId = filters.nodeId?.trim().toLowerCase();
							if (nodeId && String(record.node_id ?? '').toLowerCase() !== nodeId) return false;
							return true;
						}
					)
				);
			});

			await page.route(/\/v1\/vms\/get$/, async (route) => {
				if (state.offline) {
					await json(route, 503, { message: 'qualification fixture offline' });
					return;
				}
				const body = (route.request().postDataJSON() ?? {}) as { vm_id?: string };
				const vm = state.vms.find((item) => item.vm_id === body.vm_id);
				if (!vm) {
					await json(route, 404, { message: 'instance not found', code: 'NOT_FOUND' });
					return;
				}
				await json(route, 200, buildVmDetail(vm));
			});

			await page.route(/\/v1\/images$/, (route) => json(route, 200, QUAL_IMAGES));
			await page.route(/\/v1\/networks$/, (route) => json(route, 200, QUAL_NETWORKS));
			await page.route(/\/v1\/volumes$/, (route) => json(route, 200, QUAL_VOLUMES));
			await page.route(/\/v1\/settings\/hypervisor$/, (route) =>
				json(route, 200, {
					...mockHypervisorSettings,
					settings: { ...mockHypervisorSettings.settings, profile_id: 'default' }
				})
			);

			await page.route(/\/v1\/vms\/create$/, async (route) => {
				const payload = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				state.createRequests.push(payload);
				if (state.createGate) await state.createGate;
				await json(route, 200, {
					accepted: true,
					task_id: 'task-create-qual-001',
					vm_id: 'vm-121',
					recorded_status: 'succeeded',
					summary: 'CreateVm'
				});
			});

			await page.route(/\/v1\/vms\/mutate$/, async (route) => {
				const payload = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				state.mutateRequests.push(payload);
				const vmId = String(payload.vm_id ?? 'unknown');
				const action = String(payload.action ?? 'mutate');
				const gate = state.mutateGates.get(vmId);
				if (gate) await gate;
				const failure = state.mutateFailures.get(vmId);
				if (failure) {
					if (failure.once) state.mutateFailures.delete(vmId);
					await json(route, failure.status, failure.body);
					return;
				}
				const count = (state.taskCounts.get(vmId) ?? 0) + 1;
				state.taskCounts.set(vmId, count);
				await json(route, 200, {
					accepted: true,
					task_id: `task-${action}-${vmId}-${count}`,
					vm_id: vmId,
					summary: `${action} accepted`
				});
			});

			await page.route(/\/v1\/vms\/delete$/, async (route) => {
				const payload = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				state.deleteRequests.push(payload);
				await json(route, 200, {
					accepted: true,
					task_id: 'task-delete-vm-047-1',
					vm_id: payload.vm_id ?? 'vm-047',
					summary: 'DeleteVM accepted'
				});
			});

			await page.route(/\/v1\/tasks$/, async (route) => {
				const request = (route.request().postDataJSON() ?? {}) as {
					page?: number;
					page_size?: number;
					filters?: Record<string, string>;
					sort?: { field: string; direction: 'asc' | 'desc' };
				};
				state.taskRequests.push(request as Record<string, unknown>);
				const filters = request.filters ?? {};
				let items = [...state.tasks];
				if (filters.window === 'active') {
					items = items.filter((task) => activeStatus(task.status));
				}
				if (filters.status) {
					items = items.filter(
						(task) => task.status.toLowerCase() === filters.status.trim().toLowerCase()
					);
				}
				if (filters.query) {
					const needle = filters.query.trim().toLowerCase();
					items = items.filter((task) =>
						[task.task_id, task.operation, task.resource_id, task.resource_name].some((value) =>
							String(value ?? '')
								.toLowerCase()
								.includes(needle)
						)
					);
				}
				items.sort((a, b) => {
					if (filters.window === 'active') {
						return (b.started_unix_ms ?? 0) - (a.started_unix_ms ?? 0);
					}
					return (b.finished_unix_ms ?? b.started_unix_ms ?? 0) - (a.finished_unix_ms ?? a.started_unix_ms ?? 0);
				});
				const page = Math.max(1, Math.trunc(Number(request.page) || 1));
				const pageSize = Math.max(1, Math.min(200, Math.trunc(Number(request.page_size) || 50)));
				const totalItems = items.length;
				const totalPages = Math.max(1, Math.ceil(totalItems / pageSize));
				const start = (page - 1) * pageSize;
				await json(route, 200, {
					items: items.slice(start, start + pageSize),
					page: { page, page_size: pageSize, total_items: totalItems, total_pages: totalPages },
					filters: { applied: filters }
				});
			});

			await page.route(/\/v1\/tasks\/get$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as { task_id?: string };
				const task = state.tasks.find((item) => item.task_id === body.task_id);
				if (!task) {
					await json(route, 404, { message: 'task not found', code: 'NOT_FOUND' });
					return;
				}
				await json(route, 200, { detail: task });
			});

			await page.route(/\/v1\/architectures\/list$/, (route) =>
				json(route, 200, { architectures: [QUAL_ARCHITECTURE] })
			);
			await page.route(/\/v1\/architectures\/create$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				await json(route, 200, {
					architecture: {
						...QUAL_ARCHITECTURE,
						name: typeof body.name === 'string' && body.name ? body.name : QUAL_ARCHITECTURE.name,
						description:
							typeof body.description === 'string' ? body.description : QUAL_ARCHITECTURE.description,
						environment:
							typeof body.environment === 'string'
								? body.environment
								: QUAL_ARCHITECTURE.environment,
						status: 'draft',
						version_number: 1
					}
				});
			});
			await page.route(/\/v1\/architectures\/get$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as { id?: string };
				if (body.id !== QUAL_ARCHITECTURE.id) {
					await json(route, 404, { message: 'architecture not found', code: 'NOT_FOUND' });
					return;
				}
				await json(route, 200, {
					architecture: QUAL_ARCHITECTURE,
					design_graph_json: null,
					latest_yaml: 'kind: Architecture\nmetadata:\n  name: checkout-platform\n'
				});
			});
			await page.route(/\/v1\/architectures\/drift$/, async (route) => {
				const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
				state.driftRequests.push(body);
				await json(route, 200, body.force_refresh ? QUAL_DRIFT_REFRESHED : QUAL_DRIFT_INITIAL);
			});
		}
	};
	return fixture;
}

export function qualificationEvidenceDir(): string {
	const configured = process.env.UX16_EVIDENCE_DIR;
	if (configured) return path.resolve(configured);
	return path.resolve(fileURLToPath(new URL('../../../docs/evidence/webui-ux/', import.meta.url)));
}

export function qualificationScreenshotDir(): string {
	const configured = process.env.UX16_SCREENSHOT_DIR;
	if (configured) return path.resolve(configured);
	return path.join(qualificationEvidenceDir(), 'screenshots');
}

export function writeJourneyMetric(payload: Record<string, unknown>): void {
	const dir = process.env.UX16_METRICS_DIR
		? path.resolve(process.env.UX16_METRICS_DIR)
		: path.join(qualificationEvidenceDir(), 'journeys');
	fs.mkdirSync(dir, { recursive: true });
	const id = String(payload.journeyId ?? 'journey').replace(/[^a-zA-Z0-9._-]/g, '-');
	fs.writeFileSync(path.join(dir, `${id}.json`), `${JSON.stringify(payload, null, 2)}\n`);
}

export async function gotoQualificationPage(page: Page, pathname: string): Promise<void> {
	await page.goto(pathname);
	await waitForHydration(page);
	await page.locator('main#shell-main').waitFor({ state: 'visible' });
}
