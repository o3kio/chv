<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import { Activity } from 'lucide-svelte';
	import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';
	import VmComputeSection from './VmComputeSection.svelte';
	import VmDisksSection from './VmDisksSection.svelte';
	import VmIsoMediaSection from './VmIsoMediaSection.svelte';
	import VmNetworkSection from './VmNetworkSection.svelte';

	interface Props {
		detail: VmDetailModel;
	}

	let { detail }: Props = $props();

	// Keep the existing read-only configuration truthfully visible for fields
	// that still have no editor. Compute fields live in the Compute section.
	const configProperties = $derived(
		detail.configuration
			.filter((item) => item.label !== 'vCPUs' && item.label !== 'Allocated memory')
			.map((item) => {
				if (item.label === 'Instance ID') {
					return detail.summary.vm_id ? { ...item, copyLabel: 'Instance ID' } : { ...item };
				}
				if (item.label === 'Host ID' && detail.summary.node_id) {
					return { ...item, href: `/nodes/${detail.summary.node_id}`, copyLabel: 'Host ID' };
				}
				return { ...item };
			})
	);
</script>

<VmComputeSection
	vmId={detail.summary.vm_id}
	vmName={detail.summary.name}
	cpu={detail.summary.cpu}
	memory={detail.summary.memory}
	desiredPowerState={detail.summary.desired_power_state ?? null}
	observedPowerState={detail.summary.observed_power_state ?? null}
	powerState={detail.summary.power_state}
	powerStateSource={detail.summary.power_state_source ?? null}
	desiredGeneration={detail.summary.desired_generation}
/>

<VmDisksSection
	vmId={detail.summary.vm_id}
	vmName={detail.summary.name}
	nodeId={detail.summary.node_id}
	volumes={detail.summary.attached_volumes ?? []}
	desiredPowerState={detail.summary.desired_power_state ?? null}
	observedPowerState={detail.summary.observed_power_state ?? null}
	powerState={detail.summary.power_state}
/>

<VmIsoMediaSection
	vmId={detail.summary.vm_id}
	vmName={detail.summary.name}
	volumes={detail.summary.attached_volumes ?? []}
	nics={detail.summary.attached_nics ?? []}
	mediaAttachments={detail.summary.media_attachments ?? []}
	bootOrder={detail.summary.boot_order ?? []}
	mediaBootGate={detail.summary.media_boot_gate ?? null}
	desiredGeneration={detail.summary.desired_generation}
/>

<VmNetworkSection
	vmId={detail.summary.vm_id}
	vmName={detail.summary.name}
	nics={detail.summary.attached_nics ?? []}
	desiredPowerState={detail.summary.desired_power_state ?? null}
	runtimeStatus={detail.summary.runtime_status ?? null}
	explicitObservedPowerState={detail.summary.explicit_observed_power_state ?? null}
/>

<SectionCard title="Instance configuration" icon={Activity}>
	<PropertyGrid properties={configProperties} columns={2} />
</SectionCard>
