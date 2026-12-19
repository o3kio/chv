import { describe, expect, it } from 'vitest';
import {
	DEFAULT_VM_RESOURCES,
	HYPERVISOR_OVERRIDE_DEFINITIONS,
	VM_PRESETS,
	advertisesUnsupportedStorageClass,
	assessPlacement,
	availableStorageClasses,
	buildProvisioningReview,
	chooseImageSelection,
	chooseNetworkSelection,
	describeInheritedOverride,
	describeNetworkSelection,
	effectiveOverride,
	formatMemoryMb,
	hasFieldErrors,
	isLegacyCompatibleNetwork,
	matchingPresetId,
	normalizeProvisioningImages,
	normalizeProvisioningNetworks,
	normalizeProvisioningNodes,
	storageClassEmptyMessage,
	validateCloudInitYaml,
	validateGuestAccess,
	validateHypervisorOverrides,
	validateSshPublicKey,
	validateStep1,
	validateVmName,
	validateVmResources,
	type HypervisorSettingsLike,
	type ProvisioningNetwork,
	type ProvisioningNode,
	type Step1ValidationInput
} from './vm-provisioning.ts';
import { buildCreateVmPayload } from './create-vm-payload.ts';

const settings: HypervisorSettingsLike = {
	cpu_nested: true,
	cpu_amx: false,
	memory_shared: false,
	iommu: false,
	rng_src: '/dev/urandom',
	serial_mode: 'Socket',
	console_mode: 'Pty',
	tpm_type: null,
	tpm_socket_path: null,
	profile_id: 'default'
};

const network: ProvisioningNetwork = {
	network_id: 'net-1',
	name: 'default-net',
	health: 'healthy',
	exposure: 'private',
	attached_vms: 0,
	dhcp_enabled: true,
	ipam_mode: 'internal',
	is_default: true,
	network_class: 'bridge',
	vlan_id: null,
	l2_segment_id: '',
	mtu: null,
	dhcp_mode: 'chv',
	role: 'tenant',
	migratable: false,
	untagged: false,
	uplink_iface: ''
};

const uplinkNetwork: ProvisioningNetwork = {
	...network,
	network_id: 'net-uplink',
	name: 'uplink-net',
	is_default: false,
	uplink_iface: 'eth1'
};

function node(overrides: Partial<ProvisioningNode> = {}): ProvisioningNode {
	return {
		node_id: 'node-1',
		name: 'hv-01',
		schedulable: true,
		derived_health: 'healthy',
		cpu_threads: 16,
		memory_bytes: 64 * 1024 ** 3,
		cpu_committed: 4,
		memory_committed: 32 * 1024 ** 3,
		cpu_free: 12,
		memory_free: 32 * 1024 ** 3,
		storage_classes: [],
		network_capabilities: [],
		...overrides
	};
}

describe('vm-provisioning defaults and deliberate selection', () => {
	it('selects a single ready image but requires a deliberate choice when several are ready', () => {
		const single = chooseImageSelection(
			[
				{
					image_id: 'img-1',
					name: 'ubuntu',
					os: 'Linux',
					version: '24.04',
					status: 'ready',
					size: '2 GiB',
					last_updated: '',
					usage_count: 0
				}
			],
			''
		);
		expect(single.imageId).toBe('img-1');
		expect(single.note).toContain('only ready image');

		const multiple = chooseImageSelection(
			[
				{
					image_id: 'img-1',
					name: 'ubuntu',
					os: 'Linux',
					version: '24.04',
					status: 'ready',
					size: '',
					last_updated: '',
					usage_count: 0
				},
				{
					image_id: 'img-2',
					name: 'debian',
					os: 'Linux',
					version: '12',
					status: 'ready',
					size: '',
					last_updated: '',
					usage_count: 0
				}
			],
			''
		);
		expect(multiple.imageId).toBe('');
		expect(multiple.note).toContain('deliberately');
		expect(multiple.usable).toHaveLength(2);

		const keep = chooseImageSelection(multiple.usable, 'img-2');
		expect(keep.imageId).toBe('img-2');
	});

	it('excludes images that are not ready from selectable defaults', () => {
		const selection = chooseImageSelection(
			[
				{
					image_id: 'img-importing',
					name: 'importing',
					os: '',
					version: '',
					status: 'importing',
					size: '',
					last_updated: '',
					usage_count: 0
				}
			],
			''
		);
		expect(selection.imageId).toBe('');
		expect(selection.usable).toHaveLength(0);
		expect(selection.unusable).toHaveLength(1);
		expect(selection.note).toContain('No ready images');
	});

	it('preselects only a flagged default or sole network, never an arbitrary one of several', () => {
		expect(chooseNetworkSelection([network], '').networkId).toBe('net-1');

		const other: ProvisioningNetwork = { ...network, network_id: 'net-2', name: 'other', is_default: false };
		const noDefault = chooseNetworkSelection([{ ...network, is_default: false }, other], '');
		expect(noDefault.networkId).toBe('');
		expect(noDefault.note).toContain('No network is marked default');

		expect(chooseNetworkSelection([network, other], '').networkId).toBe('net-1');
		expect(chooseNetworkSelection([other], 'default').networkId).toBe('default');
		expect(chooseNetworkSelection([], '').note).toContain('No networks exist');
	});

	it('normalizes list rows from the real BFF shape and exposes unattached/network warnings', () => {
		const nodes = normalizeProvisioningNodes([
			{
				node_id: 'node-1',
				name: 'hv-01',
				health: 'healthy',
				placement: {
					schedulable: true,
					derived_health: 'healthy',
					cpu_threads: 16,
					memory_bytes: 100,
					cpu_committed: 4,
					memory_committed: 40,
					storage_classes: ['local', 'nfs'],
					network_capabilities: ['vlan-uplink:eth0']
				}
			}
		]);
		expect(nodes[0].cpu_free).toBe(12);
		expect(nodes[0].memory_free).toBe(60);
		expect(advertisesUnsupportedStorageClass(nodes)).toBe(true);
		expect(availableStorageClasses(nodes)).toEqual(['local']);

		const networks = normalizeProvisioningNetworks([
			{
				network_id: 'net-1',
				name: 'default-net',
				health: 'degraded',
				exposure: 'public',
				attached_vms: 0,
				dhcp_enabled: true,
				ipam_mode: 'internal',
				is_default: true,
				network_class: 'vlan-access',
				vlan_id: 200,
				l2_segment_id: 'rack-a/leaf1',
				mtu: 1400,
				dhcp_mode: 'external',
				role: 'tenant',
				migratable: true,
				untagged: false,
				uplink_iface: 'eth1',
				uplink: 'legacy-eth1'
			}
		]);
		expect(networks[0]).toMatchObject({
			network_class: 'vlan-access',
			vlan_id: 200,
			l2_segment_id: 'rack-a/leaf1',
			mtu: 1400,
			dhcp_mode: 'external',
			role: 'tenant',
			migratable: true,
			untagged: false,
			uplink_iface: 'eth1'
		});
		expect(
			normalizeProvisioningNetworks([{ network_id: 'net-2', uplink: 'legacy' }])[0].uplink_iface
		).toBe('legacy');
		const info = describeNetworkSelection('net-1', networks);
		expect(info.description).toContain('0 instances attached');
		expect(info.description).toContain('public');
		expect(info.warning).toContain('degraded');
		expect(describeNetworkSelection('default', networks).description).toContain('auto-create');
	});

	it('normalizes image rows including readiness metadata', () => {
		const images = normalizeProvisioningImages([
			{ image_id: 'img-1', name: 'ubuntu', os: 'Linux', version: '24.04', status: 'ready' }
		]);
		expect(images[0]).toMatchObject({ image_id: 'img-1', name: 'ubuntu', status: 'ready' });
	});
});

describe('vm-provisioning validation', () => {
	it('validates names with length and hyphen boundaries', () => {
		expect(validateVmName('web-01')).toBe('');
		expect(validateVmName('  ')).toContain('required');
		expect(validateVmName('Web')).toContain('lowercase');
		expect(validateVmName('-web')).toContain('hyphen');
		expect(validateVmName('web-')).toContain('hyphen');
		expect(validateVmName('a'.repeat(65))).toContain('64');
	});

	it('validates resources against BFF bounds', () => {
		expect(validateVmResources({ vcpu: 2, memoryMb: 2048, volumeSizeGb: 10 })).toEqual({});
		expect(validateVmResources({ vcpu: 0, memoryMb: 2048, volumeSizeGb: 10 }).vcpu).toBeTruthy();
		expect(validateVmResources({ vcpu: 1.5, memoryMb: 2048, volumeSizeGb: 10 }).vcpu).toBeTruthy();
		expect(validateVmResources({ vcpu: 2, memoryMb: 0, volumeSizeGb: 10 }).memoryMb).toBeTruthy();
		expect(
			validateVmResources({ vcpu: 2, memoryMb: 1024 * 1024 + 1, volumeSizeGb: 10 }).memoryMb
		).toContain('1 TiB');
		expect(validateVmResources({ vcpu: 2, memoryMb: 2048, volumeSizeGb: 65537 }).volumeSizeGb).toContain(
			'64 TiB'
		);
	});

	it('offers editable presets and detects matching/custom resource values', () => {
		expect(VM_PRESETS.length).toBeGreaterThanOrEqual(3);
		const preset = VM_PRESETS[1];
		expect(preset).toMatchObject({
			vcpu: DEFAULT_VM_RESOURCES.vcpu,
			memoryMb: DEFAULT_VM_RESOURCES.memoryMb,
			volumeSizeGb: DEFAULT_VM_RESOURCES.volumeSizeGb
		});
		expect(matchingPresetId(preset)).toBe(preset.id);
		expect(matchingPresetId({ vcpu: 3, memoryMb: 2048, volumeSizeGb: 10 })).toBeNull();
	});

	it('produces field-level errors for cloud-init YAML and contradictory generated users', () => {
		expect(validateCloudInitYaml('#cloud-config\n')).toBeUndefined();
		expect(validateCloudInitYaml('#cloud-config\npackages:\n  - nginx\n')).toBeUndefined();
		expect(validateCloudInitYaml('#cloud-config\npackages: [')).toContain('not valid YAML');
		expect(validateCloudInitYaml('#cloud-config\n- nginx\n')).toContain('mapping');
		expect(validateCloudInitYaml('#cloud-config\nusers:\n  - name: other\n', { generatedUserBlock: true })).toContain(
			"conflicts with the generated Guest access user"
		);
		expect(validateCloudInitYaml('#cloud-config\nusers:\n  - name: other\n')).toBeUndefined();
	});

	it('validates usernames and SSH public-key lines without accepting private keys', () => {
		expect(validateGuestAccess({ username: 'admin', sshKey: '', userData: '#cloud-config\n' })).toEqual(
			{}
		);
		expect(validateGuestAccess({ username: 'Admin', sshKey: '', userData: '' }).username).toBeTruthy();
		expect(validateSshPublicKey('-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n')).toContain(
			'private keys'
		);
		expect(validateSshPublicKey('ssh-ed25519 AAAA')).toBeUndefined();
		expect(validateSshPublicKey('not-a-key')).toContain('not a valid OpenSSH public key');
		expect(
			validateSshPublicKey(
				'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest admin@host\nssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ second@host'
			)
		).toBeUndefined();
	});

	it('validates hypervisor overrides with the same constraints as the BFF', () => {
		expect(validateHypervisorOverrides({})).toEqual({});
		expect(validateHypervisorOverrides({ serial_mode: 'Socket' })).toEqual({});
		expect(validateHypervisorOverrides({ serial_mode: 'bad' }).serial_mode).toBeTruthy();
		expect(validateHypervisorOverrides({ console_mode: 'bad' }).console_mode).toBeTruthy();
		expect(validateHypervisorOverrides({ tpm_type: 'bad' }).tpm_type).toBeTruthy();
		expect(validateHypervisorOverrides({ tpm_socket_path: '/run/tpm.sock' }).tpm_socket_path).toContain(
			'requires a TPM type'
		);
		expect(
			validateHypervisorOverrides({ tpm_type: 'swtpm', tpm_socket_path: 'relative.sock' })
				.tpm_socket_path
		).toContain('absolute');
		expect(
			validateHypervisorOverrides({ tpm_type: 'swtpm', tpm_socket_path: '/run/tpm.sock' })
		).toEqual({});
		expect(validateHypervisorOverrides({ rng_src: 'dev/urandom' }).rng_src).toContain('absolute');
		expect(validateHypervisorOverrides({ iommu: true }).memory_shared).toContain('Shared memory');
		expect(
			validateHypervisorOverrides({ iommu: true, memory_shared: true }).iommu
		).toBeUndefined();
	});
});

describe('vm-provisioning inheritance and effective values', () => {
	it('reports instance overrides separately from inherited global values', () => {
		expect(effectiveOverride(settings, {}, 'cpu_nested')).toMatchObject({
			value: true,
			source: 'global',
			display: 'On'
		});
		expect(effectiveOverride(settings, { cpu_nested: false }, 'cpu_nested')).toMatchObject({
			value: false,
			source: 'instance',
			display: 'Off'
		});
		expect(effectiveOverride(null, {}, 'cpu_nested').source).toBe('unavailable');
		expect(describeInheritedOverride(settings, 'serial_mode')).toBe('Inherited: Socket');
		expect(describeInheritedOverride(settings, 'tpm_type')).toBe('Inherited: Not set');
		expect(HYPERVISOR_OVERRIDE_DEFINITIONS.length).toBeGreaterThan(10);
	});

	it('describes placement compatibility from real host capacity, storage and network capabilities', () => {
		const capable = node({
			storage_classes: ['local', 'ceph'],
			network_capabilities: ['bridge', 'vlan-uplink:eth1']
		});
		expect(
			assessPlacement('auto', [capable], {
				vcpu: 2,
				memoryMb: 2048,
				volumeSizeGb: 10,
				storageClass: 'ceph',
				network: uplinkNetwork
			}).error
		).toBe('');

		const unschedulable = node({
			node_id: 'node-2',
			name: 'hv-02',
			schedulable: false,
			derived_health: 'stale'
		});
		const tooLarge = node({
			node_id: 'node-3',
			name: 'hv-03',
			cpu_free: 1,
			memory_free: 1024 ** 3
		});
		const wrongStorage = node({
			node_id: 'node-4',
			name: 'hv-04',
			storage_classes: ['local'],
			network_capabilities: []
		});
		const auto = assessPlacement('auto', [unschedulable, tooLarge, wrongStorage], {
			vcpu: 2,
			memoryMb: 4096,
			volumeSizeGb: 10,
			storageClass: 'ceph',
			network: uplinkNetwork
		});
		expect(auto.eligibleNodeIds).toEqual([]);
		expect(auto.error).toContain('No eligible host');
		expect(auto.ineligible[0].reasons[0]).toContain('not schedulable');
		expect(auto.ineligible[1].reasons.join(' ')).toContain('exceeds');
		expect(auto.ineligible[2].reasons.join(' ')).toContain('storage class ceph');
		expect(auto.detail).toContain('least-allocated');
	});

	it('explains pinned host incompatibility and missing pinned hosts instead of moving silently', () => {
		const healthy = node();
		const bad = node({ node_id: 'node-2', name: 'hv-02', schedulable: false });
		const pinned = assessPlacement('node-2', [healthy, bad], {
			vcpu: 2,
			memoryMb: 2048,
			volumeSizeGb: 10,
			storageClass: '',
			network
		});
		expect(pinned.mode).toBe('pinned');
		expect(pinned.selectedNode?.node_id).toBe('node-2');
		expect(pinned.error).toContain('Cannot pin to hv-02');
		expect(pinned.eligibleNodeIds).toEqual([]);

		const missing = assessPlacement('gone', [healthy], {
			vcpu: 2,
			memoryMb: 2048,
			volumeSizeGb: 10,
			storageClass: '',
			network
		});
		expect(missing.selectedNode).toBeNull();
		expect(missing.error).toContain('no longer available');

		const empty = assessPlacement('auto', [], {
			vcpu: 2,
			memoryMb: 2048,
			volumeSizeGb: 10,
			storageClass: '',
			network
		});
		expect(empty.error).toContain('No hosts are enrolled');
	});

	it('mirrors legacy bridge compatibility and refuses post-E03 intent on empty-capability hosts', () => {
		expect(isLegacyCompatibleNetwork(network)).toBe(true);
		expect(isLegacyCompatibleNetwork({ ...network, network_class: '' })).toBe(true);
		expect(isLegacyCompatibleNetwork({ ...network, mtu: 1500, dhcp_mode: '', role: '' })).toBe(true);
		expect(isLegacyCompatibleNetwork({ ...network, mtu: 1400 })).toBe(false);
		expect(isLegacyCompatibleNetwork({ ...network, dhcp_mode: 'external' })).toBe(false);
		expect(isLegacyCompatibleNetwork({ ...network, role: 'infra' })).toBe(false);
		expect(isLegacyCompatibleNetwork({ ...network, migratable: true })).toBe(false);
		expect(isLegacyCompatibleNetwork({ ...network, l2_segment_id: 'rack-a' })).toBe(false);
		expect(isLegacyCompatibleNetwork({ ...network, vlan_id: 100 })).toBe(false);
		expect(isLegacyCompatibleNetwork({ ...network, uplink_iface: 'eth1' })).toBe(false);

		const legacyHost = node({ network_capabilities: [] });
		const request = { vcpu: 2, memoryMb: 2048, volumeSizeGb: 10, storageClass: 'local' };
		expect(
			assessPlacement('auto', [legacyHost], { ...request, network }).eligibleNodeIds
		).toEqual(['node-1']);

		const vlanNetwork = { ...network, network_class: 'vlan-access' };
		const vlan = assessPlacement('auto', [legacyHost], { ...request, network: vlanNetwork });
		expect(vlan.eligibleNodeIds).toEqual([]);
		expect(vlan.ineligible[0].reasons.join(' ')).toContain('legacy bridge-only host');
		expect(vlan.error).toContain('No eligible host');
		expect(vlan.error).toContain('hv-01');

		const postE03 = assessPlacement('auto', [legacyHost], {
			...request,
			network: { ...network, mtu: 1400 }
		});
		expect(postE03.ineligible[0].reasons.join(' ')).toContain('post-E03 intent');
		const pinnedLegacy = assessPlacement('node-1', [legacyHost], {
			...request,
			network: { ...network, l2_segment_id: 'rack-a' }
		});
		expect(pinnedLegacy.mode).toBe('pinned');
		expect(pinnedLegacy.error).toContain('Cannot pin to hv-01');
		expect(pinnedLegacy.error).toContain('post-E03 intent');
	});

	it('requires an exact advertised network class and fails closed on uplinks', () => {
		const classedHost = node({
			network_capabilities: ['Bridge', 'vlan-access', 'vlan-uplink:ETH1']
		});
		const request = { vcpu: 2, memoryMb: 2048, volumeSizeGb: 10, storageClass: 'local' };

		expect(
			assessPlacement('auto', [classedHost], {
				...request,
				network: { ...network, network_class: 'bridge' }
			}).eligibleNodeIds
		).toEqual(['node-1']);
		expect(
			assessPlacement('auto', [classedHost], {
				...request,
				network: { ...network, network_class: 'VLAN-ACCESS', uplink_iface: 'eth1' }
			}).eligibleNodeIds
		).toEqual(['node-1']);
		const mismatch = assessPlacement('auto', [classedHost], {
			...request,
			network: { ...network, network_class: 'vxlan' }
		});
		expect(mismatch.ineligible[0].reasons.join(' ')).toContain('does not advertise network class vxlan');
		expect(mismatch.ineligible[0].reasons.join(' ')).toContain('vlan-access');

		// An empty-capability legacy host cannot satisfy a required uplink.
		const legacyUplink = assessPlacement('auto', [node({ network_capabilities: [] })], {
			...request,
			network: { ...network, uplink_iface: 'eth1' }
		});
		expect(legacyUplink.eligibleNodeIds).toEqual([]);
		expect(legacyUplink.ineligible[0].reasons.join(' ')).toContain(
			'does not advertise uplink eth1 required by the selected network (advertised: none)'
		);

		// A post-E03 host advertising a different uplink also refuses the request.
		const wrongUplink = assessPlacement('auto', [classedHost], {
			...request,
			network: { ...network, network_class: 'vlan-access', uplink_iface: 'eth9' }
		});
		expect(wrongUplink.eligibleNodeIds).toEqual([]);
		expect(wrongUplink.ineligible[0].reasons.join(' ')).toContain(
			'does not advertise uplink eth9 required by the selected network'
		);
	});

	it('only offers advertised canonical storage classes and formats memory labels', () => {
		expect(
			availableStorageClasses([
				node({ storage_classes: ['lvm', 'local-file', 'nfs', 'ceph'] }),
				node({ node_id: 'node-2', storage_classes: ['iscsi'] })
			])
		).toEqual(['local', 'iscsi', 'ceph', 'lvm']);
		expect(storageClassEmptyMessage(true)).toContain('only NFS storage');
		expect(storageClassEmptyMessage(false)).toContain('No host currently advertises');
		expect(formatMemoryMb(2048)).toBe('2 GB');
	});
});

describe('vm-provisioning step validation', () => {
	function stepInput(overrides: Partial<Step1ValidationInput> = {}): Step1ValidationInput {
		const imageState = {
			status: 'ready' as const,
			items: [
				{
					image_id: 'img-1',
					name: 'ubuntu',
					os: 'Linux',
					version: '24.04',
					status: 'ready',
					size: '',
					last_updated: '',
					usage_count: 0
				}
			],
			error: ''
		};
		const values = {
			name: 'web-01',
			imageId: 'img-1',
			networkId: 'net-1',
			placementTarget: 'auto',
			storageClass: '',
			vcpu: 2,
			memoryMb: 2048,
			volumeSizeGb: 10
		};
		return {
			values,
			imageState,
			networkState: { status: 'ready', items: [network], error: '' },
			nodeState: { status: 'ready', items: [node()], error: '' },
			imageId: values.imageId,
			imageSelection: chooseImageSelection(imageState.items, values.imageId),
			storageClasses: ['local'],
			hvOverrides: {},
			...overrides
		};
	}

	it('accepts a valid healthy selection and includes field-level errors for invalid states', () => {
		expect(hasFieldErrors(validateStep1(stepInput()))).toBe(false);

		const invalid = validateStep1(
			stepInput({
				values: {
					...stepInput().values,
					imageId: '',
					networkId: '',
					storageClass: 'ceph',
					vcpu: 0
				},
				hvOverrides: { rng_src: 'relative' }
			})
		);
		expect(invalid.image).toContain('Select an image');
		expect(invalid.network).toContain('Select a network');
		expect(invalid.vcpu).toBeTruthy();
		expect(invalid.storageClass).toContain('no longer advertised');
		expect(invalid.overrides.rng_src).toContain('absolute');
		expect(hasFieldErrors(invalid)).toBe(true);
	});

	it('blocks loading/error/empty prerequisites and unschedulable placement', () => {
		const loading = validateStep1(
			stepInput({
				imageState: { status: 'loading', items: [], error: '' },
				networkState: { status: 'error', items: [], error: 'boom' },
				nodeState: { status: 'loading', items: [], error: '' }
			})
		);
		expect(loading.image).toContain('still loading');
		expect(loading.network).toContain('Retry');
		expect(loading.placement).toContain('still loading');

		const noHosts = validateStep1(
			stepInput({ nodeState: { status: 'ready', items: [node({ schedulable: false })], error: '' } })
		);
		expect(noHosts.placement).toContain('No eligible host');
	});
});

describe('vm-provisioning review matches submitted payload', () => {
	it('derives review values from the exact create payload and shows access, network, storage and overrides', () => {
		const values = {
			name: 'app-01',
			imageId: 'img-1',
			networkId: 'net-1',
			placementTarget: 'node-1',
			vcpu: 4,
			memoryMb: 8192,
			volumeSizeGb: 40,
			storageClass: 'ceph',
			userData: '#cloud-config\npackages:\n  - nginx\n',
			username: 'deploy',
			sshKey: 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest deploy@laptop',
			hvOverrides: { cpu_nested: false, serial_mode: 'Pty' },
			vsockEnabled: true
		};
		const image = {
			image_id: 'img-1',
			name: 'ubuntu-24.04',
			os: 'Linux',
			version: '24.04',
			status: 'ready',
			size: '2 GiB',
			last_updated: '',
			usage_count: 0
		};
		const placement = assessPlacement('node-1', [node()], {
			vcpu: 4,
			memoryMb: 8192,
			volumeSizeGb: 40,
			storageClass: 'ceph',
			network
		});
		const review = buildProvisioningReview({
			values,
			image,
			network,
			placement,
			inheritedSettings: settings
		});
		expect(review.payload).toEqual(buildCreateVmPayload(values));
		expect(review.payload).toMatchObject({
			name: 'app-01',
			vcpu: 4,
			memory_mb: 8192,
			volume_size_gb: 40,
			storage_class: 'ceph',
			node_id: 'node-1',
			placement: { policy: 'explicit' },
			vsock_enabled: true
		});
		expect(review.name).toBe(review.payload.name);
		expect(review.vcpu).toBe(review.payload.vcpu);
		expect(review.memoryMb).toBe(review.payload.memory_mb);
		expect(review.volumeSizeGb).toBe(review.payload.volume_size_gb);
		expect(review.memoryLabel).toBe('8 GB');
		expect(review.storageClassLabel).toBe('ceph');
		expect(review.imageName).toBe('ubuntu-24.04');
		expect(review.networkName).toBe('default-net');
		expect(review.networkDescription).toContain('private');
		expect(review.placementSummary).toContain('Pinned to hv-01');
		expect(review.accessMethod).toContain('deploy');
		expect(review.sshKeyCount).toBe(1);
		expect(review.sshKeySummaries[0]).toContain('ssh-ed25519');
		expect(review.cloudInitPreview).toBe(review.payload.cloud_init_userdata);
		expect(review.cloudInitPreview).toContain('name: deploy');
		expect(review.cloudInitPreview).toContain('nginx');
		expect(review.customUserData).toBe(true);
		expect(review.overrides.map((row) => row.key)).toEqual(['cpu_nested', 'serial_mode']);
		expect(review.overrides[0]).toMatchObject({ value: 'Off', source: 'instance' });
		expect(review.overrides[0].inherited).toBe('Inherited: On');
		expect(review.overrideSummary).toContain('Nested virtualization');
		expect(review.vsockEnabled).toBe(true);
	});

	it('keeps automatic placement and host-default storage explicit in the review payload', () => {
		const values = {
			name: 'app-02',
			imageId: 'img-1',
			networkId: 'default',
			placementTarget: 'auto',
			vcpu: 2,
			memoryMb: 2048,
			volumeSizeGb: 10,
			storageClass: '',
			userData: '#cloud-config\n',
			username: 'admin',
			sshKey: '',
			hvOverrides: {},
			vsockEnabled: false
		};
		const review = buildProvisioningReview({
			values,
			image: null,
			network: null,
			placement: assessPlacement('auto', [node()], {
				vcpu: 2,
				memoryMb: 2048,
				volumeSizeGb: 10,
				storageClass: '',
				network: null
			}),
			inheritedSettings: null
		});
		expect(review.payload).toEqual(buildCreateVmPayload(values));
		expect(review.payload.placement).toEqual({ policy: 'least-allocated' });
		expect((review.payload as Record<string, unknown>).node_id).toBeUndefined();
		expect((review.payload as Record<string, unknown>).storage_class).toBeUndefined();
		expect(review.storageClassLabel).toBe('Host default (local)');
		expect(review.networkName).toContain('auto-create');
		expect(review.overrides).toEqual([]);
		expect(review.overrideSummary).toContain('inherit global');
		expect(review.sshKeyCount).toBe(0);
	});
});
