import { load as loadYaml } from 'js-yaml';
import { buildCreateVmPayload, type CreateVmFormValues } from './create-vm-payload.ts';

/**
 * Pure validation, defaulting, inheritance and review helpers for guided
 * instance provisioning (P4-UX11 / #1128).
 *
 * Everything here is derived from the selected API data and the same form
 * values used to build the create payload. Nothing in this module persists or
 * logs secrets (SSH public keys and cloud-init content stay in memory).
 */

export type PrerequisiteStatus = 'idle' | 'loading' | 'ready' | 'error';

export interface PrerequisiteState<T> {
	status: PrerequisiteStatus;
	items: T[];
	error: string;
}

export interface ProvisioningImage {
	image_id: string;
	name: string;
	os: string;
	version: string;
	status: string;
	size: string;
	last_updated: string;
	usage_count: number;
}

export interface ProvisioningNetwork {
	network_id: string;
	name: string;
	health: string;
	exposure: string;
	attached_vms: number;
	dhcp_enabled: boolean;
	ipam_mode: string;
	is_default: boolean;
	network_class: string;
	vlan_id: number | null;
	l2_segment_id: string;
	mtu: number | null;
	dhcp_mode: string;
	role: string;
	migratable: boolean;
	untagged: boolean;
	uplink_iface: string;
}

export interface ProvisioningNode {
	node_id: string;
	name: string;
	schedulable: boolean;
	derived_health: string;
	cpu_threads: number;
	memory_bytes: number;
	cpu_committed: number;
	memory_committed: number;
	cpu_free: number;
	memory_free: number;
	storage_classes: string[];
	network_capabilities: string[];
}

export interface HypervisorSettingsLike {
	cpu_nested?: boolean;
	cpu_amx?: boolean;
	cpu_kvm_hyperv?: boolean;
	memory_mergeable?: boolean;
	memory_hugepages?: boolean;
	memory_shared?: boolean;
	memory_prefault?: boolean;
	iommu?: boolean;
	rng_src?: string;
	watchdog?: boolean;
	landlock_enable?: boolean;
	serial_mode?: string;
	console_mode?: string;
	pvpanic?: boolean;
	tpm_type?: string | null;
	tpm_socket_path?: string | null;
	profile_id?: string | null;
	[key: string]: unknown;
}

export interface HypervisorSettingsState {
	status: PrerequisiteStatus;
	error: string;
	settings: HypervisorSettingsLike | null;
	profileId: string | null;
}

export const VM_NAME_MAX_LENGTH = 64;
export const MAX_MEMORY_MB = 1024 * 1024;
export const MAX_VOLUME_SIZE_GB = 65536;

export const DEFAULT_VM_RESOURCES = {
	vcpu: 2,
	memoryMb: 2048,
	volumeSizeGb: 10
} as const;

export interface VmResourceValues {
	vcpu: number;
	memoryMb: number;
	volumeSizeGb: number;
}

export interface VmPreset extends VmResourceValues {
	id: 'small' | 'balanced' | 'compute';
	label: string;
	description: string;
}

export const VM_PRESETS: VmPreset[] = [
	{
		id: 'small',
		label: 'Small',
		description: '1 vCPU · 1 GB memory · 10 GB boot volume',
		vcpu: 1,
		memoryMb: 1024,
		volumeSizeGb: 10
	},
	{
		id: 'balanced',
		label: 'Balanced',
		description: '2 vCPU · 2 GB memory · 10 GB boot volume',
		vcpu: 2,
		memoryMb: 2048,
		volumeSizeGb: 10
	},
	{
		id: 'compute',
		label: 'Compute',
		description: '4 vCPU · 8 GB memory · 40 GB boot volume',
		vcpu: 4,
		memoryMb: 8192,
		volumeSizeGb: 40
	}
];

export function matchingPresetId(values: VmResourceValues): VmPreset['id'] | null {
	return (
		VM_PRESETS.find(
			(preset) =>
				preset.vcpu === Number(values.vcpu) &&
				preset.memoryMb === Number(values.memoryMb) &&
				preset.volumeSizeGb === Number(values.volumeSizeGb)
		)?.id ?? null
	);
}

function asString(value: unknown, fallback = ''): string {
	return typeof value === 'string' ? value : fallback;
}

function asNumber(value: unknown, fallback = 0): number {
	const number = typeof value === 'number' ? value : Number(value);
	return Number.isFinite(number) ? number : fallback;
}

function asNullableNumber(value: unknown): number | null {
	if (typeof value === 'number') return Number.isFinite(value) ? value : null;
	if (typeof value === 'string' && value.trim() !== '') {
		const number = Number(value);
		return Number.isFinite(number) ? number : null;
	}
	return null;
}

function asBoolean(value: unknown, fallback = false): boolean {
	return typeof value === 'boolean' ? value : fallback;
}

function asStringArray(value: unknown): string[] {
	return Array.isArray(value)
		? value.filter((item): item is string => typeof item === 'string' && item.trim() !== '')
		: [];
}

export function normalizeProvisioningImages(items: unknown[]): ProvisioningImage[] {
	return items.map((raw) => {
		const item = (raw ?? {}) as Record<string, unknown>;
		return {
			image_id: asString(item.image_id),
			name: asString(item.name, asString(item.image_id)),
			os: asString(item.os),
			version: asString(item.version),
			status: asString(item.status),
			size: asString(item.size),
			last_updated: asString(item.last_updated),
			usage_count: asNumber(item.usage_count)
		};
	});
}

export function normalizeProvisioningNetworks(items: unknown[]): ProvisioningNetwork[] {
	return items.map((raw) => {
		const item = (raw ?? {}) as Record<string, unknown>;
		return {
			network_id: asString(item.network_id),
			name: asString(item.name, asString(item.network_id)),
			health: asString(item.health, 'unknown'),
			exposure: asString(item.exposure, 'private'),
			attached_vms: asNumber(item.attached_vms),
			dhcp_enabled: asBoolean(item.dhcp_enabled, true),
			ipam_mode: asString(item.ipam_mode, 'internal'),
			is_default: asBoolean(item.is_default),
			network_class: asString(item.network_class),
			vlan_id: asNullableNumber(item.vlan_id),
			l2_segment_id: asString(item.l2_segment_id),
			mtu: asNullableNumber(item.mtu),
			dhcp_mode: asString(item.dhcp_mode),
			role: asString(item.role),
			migratable: asBoolean(item.migratable),
			untagged: asBoolean(item.untagged),
			uplink_iface: asString(item.uplink_iface, asString(item.uplink))
		};
	});
}

export function normalizeProvisioningNodes(items: unknown[]): ProvisioningNode[] {
	return items.map((raw) => {
		const item = (raw ?? {}) as Record<string, unknown>;
		const placement = (item.placement ?? {}) as Record<string, unknown>;
		const cpuThreads = asNumber(placement.cpu_threads);
		const memoryBytes = asNumber(placement.memory_bytes);
		const cpuCommitted = asNumber(placement.cpu_committed);
		const memoryCommitted = asNumber(placement.memory_committed);
		return {
			node_id: asString(item.node_id),
			name: asString(item.name, asString(item.node_id)),
			schedulable: asBoolean(placement.schedulable, asBoolean(item.schedulable)),
			derived_health: asString(
				placement.derived_health,
				asString(item.health, 'unknown')
			),
			cpu_threads: cpuThreads,
			memory_bytes: memoryBytes,
			cpu_committed: cpuCommitted,
			memory_committed: memoryCommitted,
			cpu_free: asNumber(placement.cpu_free, Math.max(0, cpuThreads - cpuCommitted)),
			memory_free: asNumber(
				placement.memory_free,
				Math.max(0, memoryBytes - memoryCommitted)
			),
			storage_classes: asStringArray(placement.storage_classes),
			network_capabilities: asStringArray(placement.network_capabilities)
		};
	});
}

export function validateVmName(name: string): string {
	const trimmed = name.trim();
	if (!trimmed) return 'Name is required';
	if (trimmed.length > VM_NAME_MAX_LENGTH) {
		return `Name must be ${VM_NAME_MAX_LENGTH} characters or less`;
	}
	if (!/^[a-z0-9-]+$/.test(trimmed)) {
		return 'Name must contain only lowercase letters, numbers, and hyphens';
	}
	if (trimmed.startsWith('-') || trimmed.endsWith('-')) {
		return 'Name cannot start or end with a hyphen';
	}
	return '';
}

export interface VmResourceErrors {
	vcpu?: string;
	memoryMb?: string;
	volumeSizeGb?: string;
}

export function validateVmResources(values: VmResourceValues): VmResourceErrors {
	const errors: VmResourceErrors = {};
	const vcpu = Number(values.vcpu);
	if (!Number.isInteger(vcpu) || vcpu < 1) {
		errors.vcpu = 'vCPUs must be a whole number of at least 1.';
	}
	const memoryMb = Number(values.memoryMb);
	if (!Number.isInteger(memoryMb) || memoryMb < 1) {
		errors.memoryMb = 'Memory must be a whole number of at least 1 MB.';
	} else if (memoryMb > MAX_MEMORY_MB) {
		errors.memoryMb = 'Memory must not exceed 1 TiB (1048576 MB).';
	}
	const volumeSizeGb = Number(values.volumeSizeGb);
	if (!Number.isInteger(volumeSizeGb) || volumeSizeGb < 1) {
		errors.volumeSizeGb = 'Boot volume must be a whole number of at least 1 GB.';
	} else if (volumeSizeGb > MAX_VOLUME_SIZE_GB) {
		errors.volumeSizeGb = 'Boot volume must not exceed 64 TiB (65536 GB).';
	}
	return errors;
}

export const SERIAL_MODE_OPTIONS = ['Socket', 'Pty', 'File', 'Off', 'Null'] as const;
export const CONSOLE_MODE_OPTIONS = ['Pty', 'File', 'Off', 'Null'] as const;
export const TPM_TYPE_OPTIONS = ['swtpm'] as const;

export type OverrideValue = boolean | string | undefined;
export type OverrideMap = Record<string, OverrideValue>;

export interface HypervisorOverrideDefinition {
	key: string;
	label: string;
	kind: 'boolean' | 'select' | 'text';
	options?: readonly string[];
	consequence: string;
	placeholder?: string;
}

export const HYPERVISOR_OVERRIDE_DEFINITIONS: HypervisorOverrideDefinition[] = [
	{
		key: 'cpu_nested',
		label: 'Nested virtualization',
		kind: 'boolean',
		consequence: 'Exposes hardware virtualization extensions to the guest when the host supports them.'
	},
	{
		key: 'cpu_amx',
		label: 'AMX acceleration',
		kind: 'boolean',
		consequence: 'Exposes Intel AMX state; requires host CPU support and an AMX-aware guest.'
	},
	{
		key: 'cpu_kvm_hyperv',
		label: 'Hyper-V enlightenments',
		kind: 'boolean',
		consequence: 'Exposes Hyper-V enlightenments, primarily useful for Windows guests.'
	},
	{
		key: 'memory_mergeable',
		label: 'KSM memory deduplication',
		kind: 'boolean',
		consequence: 'Allows identical guest pages to be merged; can reduce memory isolation guarantees.'
	},
	{
		key: 'memory_hugepages',
		label: 'Huge pages',
		kind: 'boolean',
		consequence: 'Backs guest memory with huge pages; the host must reserve enough huge pages.'
	},
	{
		key: 'memory_shared',
		label: 'Shared memory',
		kind: 'boolean',
		consequence: 'Shares the guest memory mapping; required when IOMMU is enabled for this instance.'
	},
	{
		key: 'memory_prefault',
		label: 'Memory prefault',
		kind: 'boolean',
		consequence: 'Faults guest memory at boot, increasing start time and reducing runtime faults.'
	},
	{
		key: 'iommu',
		label: 'IOMMU',
		kind: 'boolean',
		consequence: 'Enables DMA isolation for passthrough; requires Shared memory to also be On.'
	},
	{
		key: 'watchdog',
		label: 'Watchdog',
		kind: 'boolean',
		consequence: 'Adds a virtual watchdog device; the guest must service it or be reset.'
	},
	{
		key: 'landlock_enable',
		label: 'Landlock sandbox',
		kind: 'boolean',
		consequence: 'Restricts hypervisor filesystem access through Landlock where the host supports it.'
	},
	{
		key: 'pvpanic',
		label: 'PV panic device',
		kind: 'boolean',
		consequence: 'Adds a paravirtual panic device so guest crashes can be reported to the host.'
	},
	{
		key: 'rng_src',
		label: 'RNG source',
		kind: 'text',
		placeholder: 'Inherit global (e.g. /dev/urandom)',
		consequence: 'Host entropy source path; must be an absolute path such as /dev/urandom.'
	},
	{
		key: 'serial_mode',
		label: 'Serial mode',
		kind: 'select',
		options: SERIAL_MODE_OPTIONS,
		consequence: 'Changes the serial transport. Socket preserves the management console stream.'
	},
	{
		key: 'console_mode',
		label: 'Console mode',
		kind: 'select',
		options: CONSOLE_MODE_OPTIONS,
		consequence: 'Changes the virtio-console backend. Off or Null disables the guest console backend.'
	},
	{
		key: 'tpm_type',
		label: 'TPM type',
		kind: 'select',
		options: TPM_TYPE_OPTIONS,
		consequence: 'Adds a virtual TPM when the host supports swtpm; usually paired with a TPM socket.'
	},
	{
		key: 'tpm_socket_path',
		label: 'TPM socket path',
		kind: 'text',
		placeholder: 'Inherit global (absolute path)',
		consequence: 'Absolute swtpm socket path; requires a TPM type override for this instance.'
	}
];

export function validateHypervisorOverrides(overrides: OverrideMap): Record<string, string> {
	const errors: Record<string, string> = {};
	const serial = overrides.serial_mode;
	if (typeof serial === 'string' && !SERIAL_MODE_OPTIONS.includes(serial as never)) {
		errors.serial_mode = `Serial mode must be one of ${SERIAL_MODE_OPTIONS.join(', ')}.`;
	}
	const consoleMode = overrides.console_mode;
	if (typeof consoleMode === 'string' && !CONSOLE_MODE_OPTIONS.includes(consoleMode as never)) {
		errors.console_mode = `Console mode must be one of ${CONSOLE_MODE_OPTIONS.join(', ')}.`;
	}
	const tpmType = overrides.tpm_type;
	if (typeof tpmType === 'string' && !TPM_TYPE_OPTIONS.includes(tpmType as never)) {
		errors.tpm_type = `TPM type must be one of ${TPM_TYPE_OPTIONS.join(', ')}.`;
	}
	const tpmSocket = overrides.tpm_socket_path;
	if (typeof tpmSocket === 'string' && tpmSocket.trim() !== '') {
		if (typeof tpmType !== 'string' || tpmType.trim() === '') {
			errors.tpm_socket_path = 'TPM socket path requires a TPM type override.';
		} else if (!tpmSocket.trim().startsWith('/')) {
			errors.tpm_socket_path = 'TPM socket path must be an absolute path.';
		}
	}
	const rng = overrides.rng_src;
	if (typeof rng === 'string' && rng.trim() !== '' && !rng.trim().startsWith('/')) {
		errors.rng_src = 'RNG source must be an absolute path such as /dev/urandom.';
	}
	if (overrides.iommu === true && overrides.memory_shared !== true) {
		errors.memory_shared = 'Shared memory must be On when IOMMU is enabled for this instance.';
	}
	return errors;
}

function formatOverrideValue(value: unknown): string {
	if (value === true) return 'On';
	if (value === false) return 'Off';
	if (typeof value === 'string') return value.trim() === '' ? 'Not set' : value;
	if (value === null) return 'Not set';
	return 'Unavailable';
}

export function inheritedOverrideValue(
	settings: HypervisorSettingsLike | null,
	key: string
): OverrideValue {
	if (!settings) return undefined;
	const value = settings[key];
	if (typeof value === 'boolean' || typeof value === 'string') return value;
	return undefined;
}

export function effectiveOverride(
	settings: HypervisorSettingsLike | null,
	overrides: OverrideMap,
	key: string
): { value: OverrideValue; source: 'instance' | 'global' | 'unavailable'; display: string } {
	const override = overrides[key];
	if (override !== undefined) {
		return { value: override, source: 'instance', display: formatOverrideValue(override) };
	}
	const inherited = inheritedOverrideValue(settings, key);
	if (inherited !== undefined) {
		return { value: inherited, source: 'global', display: formatOverrideValue(inherited) };
	}
	if (settings) {
		return { value: undefined, source: 'global', display: 'Not set' };
	}
	return { value: undefined, source: 'unavailable', display: 'Unavailable' };
}

export function describeInheritedOverride(
	settings: HypervisorSettingsLike | null,
	key: string
): string {
	if (!settings) return 'Inherited value unavailable';
	const inherited = inheritedOverrideValue(settings, key);
	return `Inherited: ${inherited === undefined ? 'Not set' : formatOverrideValue(inherited)}`;
}

export interface CloudInitFormValues {
	username: string;
	sshKey: string;
	userData: string;
}

export interface CloudInitErrors {
	username?: string;
	sshKey?: string;
	userData?: string;
}

export function hasCustomUserData(value: string): boolean {
	const trimmed = value.trim();
	return trimmed !== '' && trimmed !== '#cloud-config';
}

export function validateSshPublicKey(sshKey: string): string | undefined {
	const lines = sshKey
		.split('\n')
		.map((line) => line.trim())
		.filter((line) => line !== '');
	if (lines.length === 0) return undefined;
	if (/-----BEGIN [A-Z ]*PRIVATE KEY-----/.test(sshKey)) {
		return 'SSH private keys must never be entered; provide only an OpenSSH public key.';
	}
	const keyPattern =
		/^(?:ssh-(?:rsa|dss|ed25519)(?:-cert-v01@openssh\.com)?|ecdsa-sha2-nistp(?:256|384|521)(?:-cert-v01@openssh\.com)?|sk-(?:ssh-ed25519|ecdsa-sha2-nistp256)@openssh\.com)\s+[A-Za-z0-9+/]+={0,3}(?:\s+.*)?$/;
	for (let index = 0; index < lines.length; index += 1) {
		if (!keyPattern.test(lines[index])) {
			return `Line ${index + 1} is not a valid OpenSSH public key.`;
		}
	}
	return undefined;
}

export function describeSshKeys(sshKey: string): string[] {
	return sshKey
		.split('\n')
		.map((line) => line.trim())
		.filter((line) => line !== '')
		.map((line) => {
			const parts = line.split(/\s+/);
			const type = parts[0] ?? 'ssh-key';
			const comment = parts.slice(2).join(' ').trim();
			return comment ? `${type} (${comment})` : `${type} (${parts[1]?.length ?? 0} char key)`;
		});
}

/**
 * Validate a cloud-config YAML fragment. The wizard merge step generates a
 * `users:` block from Guest access fields, so a custom `users:` key is a real
 * contradiction rather than a harmless override.
 */
export function validateCloudInitYaml(
	userData: string,
	options: { generatedUserBlock?: boolean } = {}
): string | undefined {
	if (!hasCustomUserData(userData)) return undefined;
	const lines = userData.split('\n');
	const startIndex = lines[0]?.trim() === '#cloud-config' ? 1 : 0;
	const yamlSource = lines.slice(startIndex).join('\n');
	let parsed: unknown;
	try {
		parsed = loadYaml(yamlSource);
	} catch {
		return 'Cloud-init user data is not valid YAML. Check indentation and quoting.';
	}
	if (parsed === null || parsed === undefined) {
		return 'Cloud-init user data must contain a YAML mapping of cloud-config keys.';
	}
	if (typeof parsed !== 'object' || Array.isArray(parsed)) {
		return 'Cloud-init user data must be a YAML mapping (key: value), not a list or scalar.';
	}
	if (
		options.generatedUserBlock &&
		Object.prototype.hasOwnProperty.call(parsed as Record<string, unknown>, 'users')
	) {
		return "Custom cloud-init defines 'users', which conflicts with the generated Guest access user and SSH key. Remove 'users' or use the Guest access fields.";
	}
	return undefined;
}

export function validateGuestAccess(values: CloudInitFormValues): CloudInitErrors {
	const errors: CloudInitErrors = {};
	const username = values.username.trim();
	if (!username) {
		errors.username = 'Username is required';
	} else if (!/^[a-z_][a-z0-9_-]{0,31}$/.test(username)) {
		errors.username =
			'Username must start with a lowercase letter or underscore and contain only lowercase letters, numbers, underscores, or hyphens.';
	}
	const sshError = validateSshPublicKey(values.sshKey);
	if (sshError) errors.sshKey = sshError;
	const userDataError = validateCloudInitYaml(values.userData, { generatedUserBlock: true });
	if (userDataError) errors.userData = userDataError;
	return errors;
}

export function isImageReady(image: ProvisioningImage): boolean {
	const status = image.status.trim().toLowerCase();
	return status === '' || status === 'ready' || status === 'available';
}

export interface ImageSelection {
	imageId: string;
	usable: ProvisioningImage[];
	unusable: ProvisioningImage[];
	note: string;
}

export function chooseImageSelection(
	images: ProvisioningImage[],
	currentImageId: string
): ImageSelection {
	const usable = images.filter(isImageReady);
	const unusable = images.filter((image) => !isImageReady(image));
	const keepsCurrent = currentImageId !== '' && usable.some((i) => i.image_id === currentImageId);
	if (keepsCurrent) {
		return {
			imageId: currentImageId,
			usable,
			unusable,
			note: usable.length === 1 ? 'Only one ready image is available; selected for you.' : ''
		};
	}
	if (usable.length === 1) {
		return {
			imageId: usable[0].image_id,
			usable,
			unusable,
			note: `Preselected ${usable[0].name} because it is the only ready image. Choose another image if needed.`
		};
	}
	return {
		imageId: '',
		usable,
		unusable,
		note:
			usable.length > 1
				? 'Select an image deliberately; no image is preselected when several are ready.'
				: 'No ready images are available. Import or finish preparing an image, then retry.'
	};
}

export interface NetworkSelection {
	networkId: string;
	note: string;
}

export function chooseNetworkSelection(
	networks: ProvisioningNetwork[],
	currentNetworkId: string
): NetworkSelection {
	if (currentNetworkId === 'default') {
		return {
			networkId: 'default',
			note: 'Explicit control-plane default (auto-create) selected.'
		};
	}
	if (currentNetworkId && networks.some((n) => n.network_id === currentNetworkId)) {
		const selected = networks.find((n) => n.network_id === currentNetworkId);
		return {
			networkId: currentNetworkId,
			note: selected?.is_default ? 'Marked as the default network.' : ''
		};
	}
	const defaultNetwork = networks.find((n) => n.is_default);
	if (defaultNetwork) {
		return {
			networkId: defaultNetwork.network_id,
			note: `Preselected ${defaultNetwork.name} because it is marked as the default network.`
		};
	}
	if (networks.length === 1) {
		return {
			networkId: networks[0].network_id,
			note: `Preselected ${networks[0].name} because it is the only available network.`
		};
	}
	return {
		networkId: '',
		note:
			networks.length > 1
				? 'No network is marked default; select a network deliberately.'
				: 'No networks exist. Create one, or explicitly choose the control-plane default below.'
	};
}

export function formatMemoryCapacity(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
	const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
	const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
	const value = bytes / Math.pow(1024, exponent);
	return `${parseFloat(value.toFixed(1))} ${units[exponent]}`;
}

export function formatMemoryMb(memoryMb: number): string {
	return formatMemoryCapacity(Number(memoryMb) * 1024 * 1024);
}

export const SELECTABLE_STORAGE_CLASSES = ['local', 'iscsi', 'ceph', 'lvm'] as const;

function normalizeStorageClass(value: string): string {
	const normalized = value.trim().toLowerCase();
	if (normalized === 'local-file' || normalized === 'localdisk') return 'local';
	return normalized;
}

export function availableStorageClasses(nodes: ProvisioningNode[]): string[] {
	const available = new Set<string>();
	for (const node of nodes) {
		for (const raw of node.storage_classes) {
			const normalized = normalizeStorageClass(raw);
			if ((SELECTABLE_STORAGE_CLASSES as readonly string[]).includes(normalized)) {
				available.add(normalized);
			}
		}
	}
	return Array.from(available).sort(
		(a, b) =>
			SELECTABLE_STORAGE_CLASSES.indexOf(a as never) -
			SELECTABLE_STORAGE_CLASSES.indexOf(b as never)
	);
}

export function advertisesUnsupportedStorageClass(nodes: ProvisioningNode[]): boolean {
	return nodes.some((node) =>
		node.storage_classes.some((raw) => raw.trim().toLowerCase() === 'nfs')
	);
}

export function storageClassEmptyMessage(hasNfsNotice: boolean): string {
	return hasNfsNotice
		? 'Hosts advertise only NFS storage, which is not selectable in this guided flow; the control plane uses the host default (local) backend.'
		: 'No host currently advertises a storage class; the control plane uses the host default (local) backend.';
}

export interface CompatibilityRequest extends VmResourceValues {
	storageClass: string;
	network: ProvisioningNetwork | null;
}

/**
 * Mirrors BFF `NetworkBindingRow::legacy_compatible`: a pre-E03 agent with an
 * empty capability list may only be asked to realize this exact bridge shape.
 */
export function isLegacyCompatibleNetwork(network: ProvisioningNetwork): boolean {
	const className = network.network_class.trim().toLowerCase();
	const dhcpMode = network.dhcp_mode.trim().toLowerCase();
	const role = network.role.trim().toLowerCase();
	return (
		(className === '' || className === 'bridge') &&
		(dhcpMode === '' || dhcpMode === 'chv') &&
		(network.mtu === null || network.mtu === undefined || network.mtu === 1500) &&
		(role === '' || role === 'tenant') &&
		!network.migratable &&
		network.l2_segment_id.trim() === '' &&
		(network.vlan_id === null || network.vlan_id === undefined) &&
		network.uplink_iface.trim() === ''
	);
}

/**
 * Mirrors `node_offers_network_class` in placement.rs: an empty advertised
 * list means the legacy bridge-only agent and only admits a bridge/classless
 * legacy-compatible network; a non-empty list binds every requested class by
 * exact case-insensitive match, and no requested class is unconstrained.
 */
function nodeOffersNetworkClass(
	advertised: string[],
	requestedClass: string,
	legacyCompatible: boolean
): boolean {
	const requested = requestedClass.trim();
	if (advertised.length === 0) {
		const isBridge = requested === '' || requested.toLowerCase() === 'bridge';
		return isBridge && legacyCompatible;
	}
	if (requested === '') return true;
	return advertised.some((cap) => cap.trim().toLowerCase() === requested.toLowerCase());
}

/** Mirrors `node_offers_network_uplink`: exact `vlan-uplink:<name>` required, fail closed. */
function nodeOffersNetworkUplink(advertised: string[], requestedUplink: string): boolean {
	const wanted = `vlan-uplink:${requestedUplink.trim()}`.toLowerCase();
	return advertised.some((cap) => cap.trim().toLowerCase() === wanted);
}

export function evaluateNodeCompatibility(
	node: ProvisioningNode,
	request: CompatibilityRequest
): { eligible: boolean; reasons: string[] } {
	const reasons: string[] = [];
	if (!node.schedulable) {
		reasons.push(
			`not schedulable (health: ${node.derived_health || 'unknown'}; requires fresh healthy evidence and inventory)`
		);
		return { eligible: false, reasons };
	}
	const vcpu = Number(request.vcpu);
	const memoryMb = Number(request.memoryMb);
	if (Number.isFinite(vcpu) && vcpu > 0 && vcpu > node.cpu_free) {
		reasons.push(
			`requested ${vcpu} vCPU exceeds ${node.cpu_free} free vCPU (${node.cpu_committed} committed of ${node.cpu_threads})`
		);
	}
	if (Number.isFinite(memoryMb) && memoryMb > 0) {
		const requestedBytes = memoryMb * 1024 * 1024;
		if (requestedBytes > node.memory_free) {
			reasons.push(
				`requested ${formatMemoryMb(memoryMb)} exceeds ${formatMemoryCapacity(node.memory_free)} free memory`
			);
		}
	}
	const effectiveClass = normalizeStorageClass(request.storageClass || 'local');
	if (node.storage_classes.length > 0) {
		const offered = node.storage_classes.map(normalizeStorageClass);
		if (!offered.includes(effectiveClass)) {
			reasons.push(
				`does not advertise storage class ${effectiveClass} (advertised: ${node.storage_classes.join(', ')})`
			);
		}
	}
	const network = request.network;
	if (network) {
		const advertised = node.network_capabilities;
		const requestedClass = network.network_class.trim();
		if (!nodeOffersNetworkClass(advertised, requestedClass, isLegacyCompatibleNetwork(network))) {
			if (advertised.length === 0) {
				const nonBridgeClass =
					requestedClass !== '' && requestedClass.toLowerCase() !== 'bridge';
				reasons.push(
					nonBridgeClass
						? `host is a legacy bridge-only host and cannot offer network class ${requestedClass} (host advertises no network capabilities)`
						: 'host is a legacy bridge-only host and the selected network carries post-E03 intent (dhcp_mode, mtu, role, l2_segment_id, migratable, vlan, or an uplink)'
				);
			} else {
				reasons.push(
					`does not advertise network class ${requestedClass} (advertised: ${advertised.join(', ')})`
				);
			}
		}
		const uplink = network.uplink_iface.trim();
		if (uplink && !nodeOffersNetworkUplink(advertised, uplink)) {
			reasons.push(
				`does not advertise uplink ${uplink} required by the selected network (advertised: ${advertised.length > 0 ? advertised.join(', ') : 'none'})`
			);
		}
	}
	return { eligible: reasons.length === 0, reasons };
}

export interface PlacementAssessment {
	mode: 'auto' | 'pinned';
	summary: string;
	detail: string;
	eligibleNodeIds: string[];
	selectedNode: ProvisioningNode | null;
	ineligible: { node: ProvisioningNode; reasons: string[] }[];
	error: string;
}

export function assessPlacement(
	placementTarget: string,
	nodes: ProvisioningNode[],
	request: CompatibilityRequest
): PlacementAssessment {
	const evaluated = nodes.map((node) => ({
		node,
		...evaluateNodeCompatibility(node, request)
	}));
	const eligible = evaluated.filter((item) => item.eligible);
	const ineligible = evaluated
		.filter((item) => !item.eligible)
		.map((item) => ({ node: item.node, reasons: item.reasons }));
	const eligibleIds = eligible.map((item) => item.node.node_id);

	const allocatable = (node: ProvisioningNode) =>
		`${node.name}: ${node.cpu_free} allocatable vCPU, ${formatMemoryCapacity(node.memory_free)} allocatable memory`;

	if (placementTarget === 'auto') {
		const summary = `Automatic — least allocated (${eligible.length} eligible host${eligible.length === 1 ? '' : 's'})`;
		const detail =
			'Automatic placement uses policy least-allocated: the control plane picks the eligible host with the lowest committed vCPU ratio, then memory ratio. It evaluates fresh health and inventory evidence, committed capacity, and advertised storage/network capabilities.' +
			(eligible.length > 0
				? ` Current eligible hosts: ${eligible.map((item) => allocatable(item.node)).join(' · ')}.`
				: '');
		if (nodes.length === 0) {
			return {
				mode: 'auto',
				summary,
				detail,
				eligibleNodeIds: eligibleIds,
				selectedNode: null,
				ineligible,
				error: 'No hosts are enrolled for placement. Enroll or recover a host before creating an instance.'
			};
		}
		const error =
			eligible.length === 0
				? `No eligible host can run this request. ${summarizeIneligible(ineligible)}`
				: '';
		return {
			mode: 'auto',
			summary,
			detail,
			eligibleNodeIds: eligibleIds,
			selectedNode: null,
			ineligible,
			error
		};
	}

	const selected = nodes.find((node) => node.node_id === placementTarget) ?? null;
	const selectedEvaluation = evaluated.find((item) => item.node.node_id === placementTarget);
	const summary = selected ? `Pinned to ${selected.name}` : `Pin to ${placementTarget || 'selected host'}`;
	const detail = selected
		? `Explicit placement pins this instance to ${selected.name} (${selected.node_id}). The control plane records the placement decision before creating the instance; stale or incompatible host state refuses the request rather than moving it. Host allocatable resources: ${selected.cpu_free} vCPU, ${formatMemoryCapacity(selected.memory_free)} memory.`
		: 'The selected host is not in the current host list. Choose another host or use Automatic placement.';
	let error = '';
	if (!selected) {
		error = 'Selected host is no longer available; choose another host or Automatic placement.';
	} else if (selectedEvaluation && !selectedEvaluation.eligible) {
		error = `Cannot pin to ${selected.name}: ${selectedEvaluation.reasons.join('; ')}.`;
	}
	return {
		mode: 'pinned',
		summary,
		detail,
		eligibleNodeIds: selected && selectedEvaluation?.eligible ? [selected.node_id] : [],
		selectedNode: selected,
		ineligible,
		error
	};
}

function summarizeIneligible(ineligible: { node: ProvisioningNode; reasons: string[] }[]): string {
	return ineligible
		.slice(0, 3)
		.map((item) => `${item.node.name}: ${item.reasons.join(', ')}`)
		.join(' · ');
}

export function describeNetworkSelection(
	networkId: string,
	networks: ProvisioningNetwork[]
): { description: string; warning: string } {
	if (networkId === 'default') {
		return {
			description:
				'Explicit auto-create default network: no existing network is referenced. The control plane attempts to create/use the default network ("default") during create.',
			warning: ''
		};
	}
	const network = networks.find((item) => item.network_id === networkId);
	if (!network) {
		return { description: 'No network selected.', warning: '' };
	}
	const attached =
		network.attached_vms === 0
			? 'Unattached — 0 instances attached (new attachments are allowed)'
			: `${network.attached_vms} instance${network.attached_vms === 1 ? '' : 's'} attached`;
	const description = `Exposure: ${network.exposure || 'unknown'} · Health: ${network.health || 'unknown'} · ${network.dhcp_enabled ? 'DHCP enabled' : 'DHCP disabled'} · Addressing: ${network.ipam_mode || 'unknown'} · ${attached}.`;
	const health = network.health.trim().toLowerCase();
	const warning =
		health && health !== 'healthy' && health !== 'ok'
			? `Selected network health is ${network.health}; connectivity depends on network reconciliation.`
			: '';
	return { description, warning };
}

export function describeImageSelection(image: ProvisioningImage | null): string {
	if (!image) return 'No image selected.';
	const details = [image.os, image.version].filter(Boolean).join(' ');
	return `${image.name}${details ? ` · ${details}` : ''} · Status: ${image.status || 'unknown'}${image.size ? ` · ${image.size}` : ''}`;
}

export interface Step1Values extends VmResourceValues {
	name: string;
	imageId: string;
	networkId: string;
	placementTarget: string;
	storageClass: string;
}

export interface Step1ValidationInput {
	values: Step1Values;
	imageState: PrerequisiteState<ProvisioningImage>;
	networkState: PrerequisiteState<ProvisioningNetwork>;
	nodeState: PrerequisiteState<ProvisioningNode>;
	imageId: string;
	imageSelection: ImageSelection;
	storageClasses: string[];
	hvOverrides: OverrideMap;
}

export interface Step1FieldErrors {
	name?: string;
	image?: string;
	network?: string;
	placement?: string;
	vcpu?: string;
	memoryMb?: string;
	volumeSizeGb?: string;
	storageClass?: string;
	overrides: Record<string, string>;
}

export function validateStep1(input: Step1ValidationInput): Step1FieldErrors {
	const { values, imageState, networkState, nodeState } = input;
	const errors: Step1FieldErrors = { overrides: {} };
	const nameError = validateVmName(values.name);
	if (nameError) errors.name = nameError;
	Object.assign(errors, validateVmResources(values));

	if (imageState.status === 'loading' || imageState.status === 'idle') {
		errors.image = 'Images are still loading.';
	} else if (imageState.status === 'error') {
		errors.image = 'Images could not be loaded. Retry loading or import an image.';
	} else if (input.imageSelection.usable.length === 0) {
		errors.image = 'No ready images are available. Import or finish preparing an image.';
	} else if (!values.imageId) {
		errors.image = 'Select an image deliberately.';
	} else if (!input.imageSelection.usable.some((i) => i.image_id === values.imageId)) {
		errors.image = 'Selected image is not ready for use.';
	}

	if (networkState.status === 'loading' || networkState.status === 'idle') {
		errors.network = 'Networks are still loading.';
	} else if (networkState.status === 'error') {
		errors.network = 'Networks could not be loaded. Retry loading or create a network.';
	} else if (!values.networkId) {
		errors.network =
			networkState.items.length === 0
				? 'No networks exist. Create one or explicitly choose the control-plane default.'
				: 'Select a network deliberately.';
	} else if (
		values.networkId !== 'default' &&
		!networkState.items.some((n) => n.network_id === values.networkId)
	) {
		errors.network = 'Selected network is no longer available.';
	}

	if (nodeState.status === 'loading' || nodeState.status === 'idle') {
		errors.placement = 'Host placement data is still loading.';
	} else if (nodeState.status === 'error') {
		errors.placement = 'Host placement data could not be loaded. Retry before creating.';
	} else if (nodeState.items.length === 0) {
		errors.placement =
			'No hosts are enrolled for placement. Enroll or recover a host before creating an instance.';
	} else {
		const selectedNetwork =
			networkState.items.find((n) => n.network_id === values.networkId) ?? null;
		const assessment = assessPlacement(values.placementTarget, nodeState.items, {
			vcpu: values.vcpu,
			memoryMb: values.memoryMb,
			volumeSizeGb: values.volumeSizeGb,
			storageClass: values.storageClass,
			network: selectedNetwork
		});
		if (assessment.error) errors.placement = assessment.error;
	}

	if (
		values.storageClass &&
		!input.storageClasses.includes(values.storageClass)
	) {
		errors.storageClass = `Storage class ${values.storageClass} is no longer advertised by any host.`;
	}
	errors.overrides = validateHypervisorOverrides(input.hvOverrides);
	return errors;
}

export function hasFieldErrors(errors: Step1FieldErrors): boolean {
	const { overrides, ...fields } = errors;
	return Object.keys(fields).length > 0 || Object.keys(overrides).length > 0;
}

export interface ProvisioningReviewInput {
	values: CreateVmFormValues;
	image: ProvisioningImage | null;
	network: ProvisioningNetwork | null;
	placement: PlacementAssessment;
	inheritedSettings: HypervisorSettingsLike | null;
}

export interface OverrideReviewRow {
	key: string;
	label: string;
	value: string;
	inherited: string;
	source: 'instance' | 'global' | 'unavailable';
	consequence: string;
}

export interface ProvisioningReview {
	payload: ReturnType<typeof buildCreateVmPayload>;
	name: string;
	imageName: string;
	imageDetails: string;
	networkName: string;
	networkDescription: string;
	networkWarning: string;
	placementSummary: string;
	placementDetail: string;
	vcpu: number;
	memoryMb: number;
	memoryLabel: string;
	volumeSizeGb: number;
	storageClass: string;
	storageClassLabel: string;
	accessMethod: string;
	username: string;
	sshKeyCount: number;
	sshKeySummaries: string[];
	cloudInitSummary: string;
	cloudInitPreview: string;
	customUserData: boolean;
	overrides: OverrideReviewRow[];
	overrideSummary: string;
	vsockEnabled: boolean;
}

export function buildProvisioningReview(input: ProvisioningReviewInput): ProvisioningReview {
	const payload = buildCreateVmPayload(input.values);
	const username = input.values.username.trim();
	const sshKeySummaries = describeSshKeys(input.values.sshKey);
	const hasSsh = sshKeySummaries.length > 0;
	const customUserData = hasCustomUserData(input.values.userData);
	const cloudInitPreview = payload.cloud_init_userdata ?? '';
	const cloudInitSummary = !cloudInitPreview
		? 'None — the image default account/configuration is used.'
		: `Generated cloud-init: user ${username || 'admin'}${hasSsh ? ', SSH authorized keys' : ''}${customUserData ? ', custom YAML appended' : ''}.`;
	const accessMethod = hasSsh
		? `Cloud-init user ${username || 'admin'} with SSH public key${hasSsh && sshKeySummaries.length > 1 ? 's' : ''}${customUserData ? ' and custom cloud-init' : ''}`
		: customUserData
			? `Cloud-init user ${username || 'admin'} with custom user data (no SSH key configured here)`
			: `Cloud-init user ${username || 'admin'} (no SSH key configured; use console or image credentials)`;

	const overrides: OverrideReviewRow[] = HYPERVISOR_OVERRIDE_DEFINITIONS.filter(
		(definition) => input.values.hvOverrides[definition.key] !== undefined
	).map((definition) => {
		const effective = effectiveOverride(
			input.inheritedSettings,
			input.values.hvOverrides,
			definition.key
		);
		return {
			key: definition.key,
			label: definition.label,
			value: effective.display,
			inherited: describeInheritedOverride(input.inheritedSettings, definition.key),
			source: effective.source,
			consequence: definition.consequence
		};
	});
	const overrideSummary =
		overrides.length === 0
			? 'No overrides — all supported hypervisor settings inherit global values.'
			: `${overrides.length} instance override${overrides.length === 1 ? '' : 's'}: ${overrides.map((row) => `${row.label} = ${row.value}`).join(', ')}`;

	const networkId = payload.network_id;
	const networkDescription =
		networkId === 'default' && !input.network
			? 'Explicit auto-create default network (control plane managed).'
			: describeNetworkSelection(networkId, input.network ? [input.network] : []).description;
	const networkWarning = input.network
		? describeNetworkSelection(input.network.network_id, [input.network]).warning
		: '';
	const storageClassLabel = payload.storage_class
		? payload.storage_class
		: 'Host default (local)';

	return {
		payload,
		name: payload.name,
		imageName: input.image?.name ?? input.values.imageId,
		imageDetails: describeImageSelection(input.image),
		networkName:
			input.network?.name ??
			(networkId === 'default' ? 'default (auto-create by control plane)' : networkId),
		networkDescription,
		networkWarning,
		placementSummary: input.placement.summary,
		placementDetail: input.placement.detail,
		vcpu: payload.vcpu,
		memoryMb: payload.memory_mb,
		memoryLabel: formatMemoryMb(payload.memory_mb),
		volumeSizeGb: payload.volume_size_gb,
		storageClass: payload.storage_class ?? '',
		storageClassLabel,
		accessMethod,
		username: username || 'admin',
		sshKeyCount: sshKeySummaries.length,
		sshKeySummaries,
		cloudInitSummary,
		cloudInitPreview,
		customUserData,
		overrides,
		overrideSummary,
		vsockEnabled: Boolean(input.values.vsockEnabled)
	};
}
