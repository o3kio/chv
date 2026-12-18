export interface CreateVmFormValues {
	name: string;
	imageId: string;
	networkId: string;
	placementTarget: string;
	vcpu: number;
	memoryMb: number;
	volumeSizeGb: number;
	userData: string;
	username: string;
	sshKey: string;
	hvOverrides: Record<string, boolean | string | undefined>;
	vsockEnabled: boolean;
}

export function buildCreateVmPayload(values: CreateVmFormValues) {
	const username = values.username.trim();
	const sshKey = values.sshKey.trim();
	const userData = values.userData.trim();
	const hasUser = username !== '';
	const hasSshKey = sshKey !== '';
	const hasCustomUserdata = userData !== '' && userData !== '#cloud-config';
	let cloudInitUserdata: string | undefined;

	if (hasUser || hasSshKey || hasCustomUserdata) {
		const parts: string[] = ['#cloud-config'];
		if (hasUser || hasSshKey) {
			parts.push('users:');
			parts.push(`  - name: ${username || 'admin'}`);
			parts.push('    sudo: ALL=(ALL) NOPASSWD:ALL');
			parts.push('    shell: /bin/bash');
			if (hasSshKey) {
				parts.push('    ssh_authorized_keys:');
				for (const key of sshKey.split('\n').filter((k) => k.trim())) {
					parts.push(`      - ${key.trim()}`);
				}
			}
		}
		if (hasCustomUserdata) {
			const customLines = userData.split('\n');
			const startIdx = customLines[0].trim() === '#cloud-config' ? 1 : 0;
			const extra = customLines.slice(startIdx).join('\n').trim();
			if (extra) parts.push(extra);
		}
		cloudInitUserdata = parts.join('\n') + '\n';
	}

	const overrides: Record<string, boolean | string> = {};
	for (const [key, value] of Object.entries(values.hvOverrides)) {
		if (value !== undefined) overrides[key] = value;
	}

	const placementTarget = values.placementTarget;
	return {
		name: values.name.trim(),
		image_id: values.imageId,
		network_id: values.networkId || 'default',
		vcpu: values.vcpu,
		memory_mb: values.memoryMb,
		volume_size_gb: values.volumeSizeGb,
		requested_by: 'webui',
		...(placementTarget === 'auto'
			? { placement: { policy: 'least-allocated' as const } }
			: { node_id: placementTarget, placement: { policy: 'explicit' as const } }),
		...(cloudInitUserdata ? { cloud_init_userdata: cloudInitUserdata } : {}),
		...(Object.keys(overrides).length > 0 ? { hypervisor_overrides: overrides } : {}),
		...(values.vsockEnabled ? { vsock_enabled: true } : {})
	};
}
