<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import VmAdvancedOverrides from './VmAdvancedOverrides.svelte';
	import VmPrerequisiteFields from './VmPrerequisiteFields.svelte';
	import {
		VM_PRESETS,
		formatMemoryMb,
		type HypervisorSettingsState,
		type ImageSelection,
		type OverrideMap,
		type PlacementAssessment,
		type PrerequisiteState,
		type ProvisioningImage,
		type ProvisioningNetwork,
		type ProvisioningNode,
		type Step1FieldErrors,
		type VmPreset
	} from '#lib/webui/vm-provisioning.ts';

	interface Props {
		name: string;
		imageId: string;
		networkId: string;
		placementTarget: string;
		vcpu: number;
		memoryMb: number;
		volumeSizeGb: number;
		storageClass: string;
		errors: Step1FieldErrors;
		imageState: PrerequisiteState<ProvisioningImage>;
		networkState: PrerequisiteState<ProvisioningNetwork>;
		nodeState: PrerequisiteState<ProvisioningNode>;
		hypervisorState: HypervisorSettingsState;
		imageSelection: ImageSelection;
		imageDetails: string;
		networkInfo: { description: string; warning: string };
		placementAssessment: PlacementAssessment;
		storageClasses: string[];
		hasNfsNotice: boolean;
		matchingPreset: VmPreset['id'] | null;
		advancedOpen: boolean;
		hvOverrides: OverrideMap;
		vsockEnabled: boolean;
		submitting: boolean;
		onNameBlur?: () => void;
		onSelectPreset: (preset: VmPreset) => void;
		onRetryImages?: () => void;
		onRetryNetworks?: () => void;
		onRetryNodes?: () => void;
		onRetryHypervisor?: () => void;
	}

	let {
		name = $bindable(),
		imageId = $bindable(),
		networkId = $bindable(),
		placementTarget = $bindable(),
		vcpu = $bindable(),
		memoryMb = $bindable(),
		volumeSizeGb = $bindable(),
		storageClass = $bindable(),
		errors,
		imageState,
		networkState,
		nodeState,
		hypervisorState,
		imageSelection,
		imageDetails,
		networkInfo,
		placementAssessment,
		storageClasses,
		hasNfsNotice,
		matchingPreset,
		advancedOpen = $bindable(),
		hvOverrides = $bindable(),
		vsockEnabled = $bindable(),
		submitting,
		onNameBlur,
		onSelectPreset,
		onRetryImages,
		onRetryNetworks,
		onRetryNodes,
		onRetryHypervisor
	}: Props = $props();
</script>

<div class="space-y-5">
	<FormField label="Name" error={errors.name} required labelFor="vm-name">
		<Input
			id="vm-name"
			bind:value={name}
			placeholder="my-instance"
			disabled={submitting}
			data-focus-initial
			onblur={onNameBlur}
		/>
	</FormField>

	<VmPrerequisiteFields
		bind:imageId
		bind:networkId
		bind:placementTarget
		{errors}
		{imageState}
		{networkState}
		{nodeState}
		{imageSelection}
		{imageDetails}
		{networkInfo}
		{placementAssessment}
		{submitting}
		{onRetryImages}
		{onRetryNetworks}
		{onRetryNodes}
	/>

	<div>
		<p class="text-sm font-medium text-ink">Resource preset</p>
		<div class="mt-1 flex flex-wrap gap-2" role="group" aria-label="Resource presets">
			{#each VM_PRESETS as preset}
				<button
					type="button"
					aria-pressed={matchingPreset === preset.id}
					onclick={() => onSelectPreset(preset)}
					disabled={submitting}
					class="rounded-sm border px-3 py-1.5 text-left text-xs transition-colors {matchingPreset === preset.id ? 'border-primary bg-primary/10 text-ink' : 'border-line text-muted hover:bg-chrome'}"
					title={preset.description}
				>
					<span class="block font-medium">{preset.label}</span>
					<span class="block">{preset.description}</span>
				</button>
			{/each}
		</div>
		<p class="text-xs text-muted mt-1">
			{matchingPreset
				? 'Preset applied; every resource field remains editable.'
				: 'Custom resources — edit vCPUs, memory, or boot volume below.'}
		</p>
	</div>

	<div class="grid grid-cols-2 gap-4">
		<FormField label="vCPUs" labelFor="vm-vcpu" error={errors.vcpu}>
			<Input id="vm-vcpu" type="number" bind:value={vcpu} min={1} disabled={submitting} />
		</FormField>
		<FormField
			label="Memory (MB)"
			labelFor="vm-memory"
			error={errors.memoryMb}
			helper={`Effective allocated memory: ${formatMemoryMb(Number(memoryMb) || 0)}`}
		>
			<Input id="vm-memory" type="number" bind:value={memoryMb} min={1} step={512} disabled={submitting} />
		</FormField>
	</div>

	<FormField label="Boot volume size (GB)" labelFor="vm-disk-size" error={errors.volumeSizeGb}>
		<Input id="vm-disk-size" type="number" bind:value={volumeSizeGb} min={1} max={65536} disabled={submitting} />
	</FormField>

	<FormField label="Boot volume storage class" labelFor="vm-storage-class" error={errors.storageClass}>
		<select
			id="vm-storage-class"
			bind:value={storageClass}
			class="h-9 w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm"
			disabled={submitting}
		>
			<option value="">Host default (local)</option>
			{#each storageClasses as storageOption}
				<option value={storageOption}>{storageOption}</option>
			{/each}
		</select>
		{#if storageClasses.length === 0}
			<p class="text-xs text-muted mt-1">
				No host currently advertises a storage class; the control plane uses the host default
				(local) backend.
			</p>
		{:else}
			<p class="text-xs text-muted mt-1">
				Only classes advertised by current hosts are selectable. Placement also checks storage
				capability for the chosen class.
			</p>
		{/if}
		{#if hasNfsNotice}
			<p class="text-xs text-warning mt-1">
				A host advertises NFS, but NFS boot volumes require an export linkage not configured in
				this guided flow, so NFS is not offered here.
			</p>
		{/if}
	</FormField>

	<VmAdvancedOverrides
		bind:advancedOpen
		bind:hvOverrides
		bind:vsockEnabled
		settingsState={hypervisorState}
		errors={errors.overrides}
		{submitting}
		onRetry={onRetryHypervisor}
	/>
</div>
