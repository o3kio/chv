<script lang="ts">
	import {
		Cpu, MemoryStick, Plug, Shield, Monitor,
		Settings, Activity
	} from 'lucide-svelte';
	import PageHeaderWithAction from '#lib/components/shell/PageHeaderWithAction.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import HypervisorToggle from '#lib/components/settings/HypervisorToggle.svelte';
	import HypervisorSelectField from '#lib/components/settings/HypervisorSelectField.svelte';
	import HypervisorTextField from '#lib/components/settings/HypervisorTextField.svelte';
	import HypervisorProfilePanel from '#lib/components/settings/HypervisorProfilePanel.svelte';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import {
		updateHypervisorSettings,
		applyHypervisorProfile,
		type HypervisorSettings,
		type HypervisorProfile
	} from '#lib/bff/hypervisor-settings.ts';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();

	const token = getStoredToken() ?? undefined;

	let settings = $state<HypervisorSettings | null>(null);
	let profiles = $state<HypervisorProfile[]>([]);
	let selectedProfileId = $state<string>('');

	$effect(() => {
		const s = data.hypervisor?.settings ?? null;
		const p = data.hypervisor?.profiles ?? [];
		settings = s;
		profiles = p;
		selectedProfileId = s?.profile_id ?? '';
	});
	let saving = $state(false);

	let debounceTimer: ReturnType<typeof setTimeout>;
	function debouncedSave(patch: Partial<HypervisorSettings>) {
		clearTimeout(debounceTimer);
		debounceTimer = setTimeout(() => doSave(patch), 300);
	}

	async function doSave(patch: Partial<HypervisorSettings>) {
		if (!settings) return;
		saving = true;
		try {
			const res = await updateHypervisorSettings(patch, token);
			settings = res.settings;
			selectedProfileId = res.settings.profile_id ?? '';
			toast.success('Hypervisor settings saved');
		} catch (err: any) {
			toast.error(err.message || 'Could not save hypervisor settings');
		} finally {
			saving = false;
		}
	}

	function handleToggle(field: keyof HypervisorSettings, value: boolean) {
		if (!settings) return;
		settings = { ...settings, [field]: value };
		debouncedSave({ [field]: value });
	}

	function handleStringChange(field: keyof HypervisorSettings, value: string) {
		if (!settings) return;
		settings = { ...settings, [field]: value };
		debouncedSave({ [field]: value });
	}

	async function handleApplyProfile(profileId: string) {
		if (!profileId) return;
		try {
			const res = await mutateWithRefresh(
				() => applyHypervisorProfile(profileId, token),
				{
					successMessage: 'Profile applied',
					errorMessage: 'Could not apply hypervisor profile',
				}
			);
			settings = res.settings;
			selectedProfileId = res.settings.profile_id ?? '';
		} catch (err: any) {
			// Error already toasted by mutateWithRefresh
		}
	}

	async function handleResetToDefaults() {
		if (!settings) return;
		const defaults: Partial<HypervisorSettings> = {
			cpu_nested: false,
			cpu_amx: false,
			cpu_kvm_hyperv: false,
			memory_mergeable: false,
			memory_hugepages: false,
			memory_shared: false,
			memory_prefault: false,
			iommu: false,
			rng_src: '/dev/urandom',
			watchdog: false,
			landlock_enable: false,
			serial_mode: 'Socket',
			console_mode: 'Pty',
			pvpanic: false,
			tpm_type: null,
			tpm_socket_path: null,
			profile_id: null
		};
		settings = { ...settings, ...defaults };
		await doSave(defaults);
	}

	const pageDef = {
		href: '/settings/hypervisor',
		navLabel: 'Hypervisor',
		title: 'Hypervisor settings',
		eyebrow: 'Settings / Expert detail',
		description: 'Expert detail for hypervisor parameters and global defaults. Applies to new instances as reported by the control plane.',
		icon: Settings
	};
</script>

<div class="inventory-page">
	<PageHeaderWithAction page={pageDef}>
		{#snippet actions()}
			{#if saving}
				<div class="save-status">
					<Activity size={12} class="animate-pulse" />
					<span>Saving…</span>
				</div>
			{/if}
		{/snippet}
	</PageHeaderWithAction>

	{#if data.hypervisor?.state === 'error'}
		<ErrorState title="Hypervisor settings unavailable" description="Could not load hypervisor settings from the control plane." />
	{:else if !settings}
		<div class="skeleton-grid" aria-busy="true" aria-label="Loading hypervisor settings"></div>
	{:else}
		<div class="inventory-metrics">
			<CompactMetricCard label="Nested virtualization" value={settings.cpu_nested ? 'On' : 'Off'} color={settings.cpu_nested ? 'primary' : undefined} />
			<CompactMetricCard label="Landlock sandbox" value={settings.landlock_enable ? 'On' : 'Off'} color={settings.landlock_enable ? 'primary' : undefined} />
			<CompactMetricCard label="Huge pages" value={settings.memory_hugepages ? 'On' : 'Off'} />
			<CompactMetricCard label="Profile" value={profiles.find(p => p.id === settings?.profile_id)?.name ?? 'Custom'} color="primary" />
		</div>

		<main class="inventory-main">
			<div class="settings-content">
				<SectionCard title="CPU" icon={Cpu}>
					<div class="params-grid">
						<HypervisorToggle checked={settings.cpu_nested} label="Nested virtualization" description="Allow guests to run virtual machines (KVM nested virtualization)." onchange={(v) => handleToggle('cpu_nested', v)} />
						<HypervisorToggle checked={settings.cpu_amx} label="AMX acceleration" description="Enable Advanced Matrix Extensions for compute-dense instances." onchange={(v) => handleToggle('cpu_amx', v)} />
						<HypervisorToggle checked={settings.cpu_kvm_hyperv} label="Hyper-V enlightenments" description="Enable KVM Hyper-V enlightenment features for Windows guests." onchange={(v) => handleToggle('cpu_kvm_hyperv', v)} />
					</div>
				</SectionCard>

				<SectionCard title="Memory" icon={MemoryStick}>
					<div class="params-grid">
						<HypervisorToggle checked={settings.memory_mergeable} label="KSM memory deduplication" description="Enable kernel same-page merging (KSM) to increase memory density." onchange={(v) => handleToggle('memory_mergeable', v)} />
						<HypervisorToggle checked={settings.memory_hugepages} label="Huge pages" description="Back guest memory with huge pages for TLB performance." onchange={(v) => handleToggle('memory_hugepages', v)} />
						<HypervisorToggle checked={settings.memory_shared} label="Shared memory" description="Allow memory sharing between host and guest processes." onchange={(v) => handleToggle('memory_shared', v)} />
						<HypervisorToggle checked={settings.memory_prefault} label="Memory prefault" description="Pre-fault guest memory at allocation time to avoid runtime faults." onchange={(v) => handleToggle('memory_prefault', v)} />
					</div>
				</SectionCard>

				<SectionCard title="Devices and I/O" icon={Plug}>
					<div class="params-grid">
						<HypervisorToggle checked={settings.iommu} label="IOMMU" description="Enable hardware I/O virtualization and DMA remapping." onchange={(v) => handleToggle('iommu', v)} />
						<HypervisorToggle checked={settings.watchdog} label="Watchdog" description="Enable a guest watchdog for automatic crash recovery." onchange={(v) => handleToggle('watchdog', v)} />
						<HypervisorToggle checked={settings.pvpanic} label="PV panic device" description="Enable paravirtualized panic notification for clean shutdowns." onchange={(v) => handleToggle('pvpanic', v)} />
						<HypervisorTextField label="RNG source" value={settings.rng_src} onchange={(v) => handleStringChange('rng_src', v)} />
					</div>
				</SectionCard>

				<SectionCard title="Serial and console" icon={Monitor}>
					<div class="params-grid">
						<HypervisorSelectField label="Serial mode" value={settings.serial_mode} options={[{ value: 'Socket', label: 'Socket' }, { value: 'Pty', label: 'Pty' }, { value: 'File', label: 'File' }, { value: 'Off', label: 'Off' }]} onchange={(v) => handleStringChange('serial_mode', v)} />
						<HypervisorSelectField label="Console mode" value={settings.console_mode} options={[{ value: 'Pty', label: 'Pty' }, { value: 'File', label: 'File' }, { value: 'Off', label: 'Off' }]} onchange={(v) => handleStringChange('console_mode', v)} />
						<HypervisorTextField label="TPM type" value={settings.tpm_type ?? ''} onchange={(v) => handleStringChange('tpm_type', v || null as any)} />
						<HypervisorTextField label="TPM socket path" value={settings.tpm_socket_path ?? ''} onchange={(v) => handleStringChange('tpm_socket_path', v || null as any)} />
					</div>
				</SectionCard>

				<SectionCard title="Security" icon={Shield}>
					<div class="params-grid">
						<HypervisorToggle checked={settings.landlock_enable} label="Landlock sandbox" description="Enable Landlock LSM sandboxing for instance isolation." onchange={(v) => handleToggle('landlock_enable', v)} />
					</div>
				</SectionCard>
			</div>

			<aside class="support-area">
				<HypervisorProfilePanel
					{profiles}
					currentProfileId={settings.profile_id}
					bind:selectedProfileId
					{saving}
					onApply={handleApplyProfile}
					onReset={handleResetToDefaults}
				/>
			</aside>
		</main>
	{/if}
</div>

<style>
	.inventory-page {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.save-status {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: 10px;
		font-weight: 800;
		color: var(--color-primary);
	}

	.inventory-metrics {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
		gap: 0.75rem;
	}

	.inventory-main {
		display: grid;
		grid-template-columns: 1fr 300px;
		gap: 1rem;
		align-items: start;
	}

	.settings-content {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.params-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(300px, 1fr));
		gap: 1.25rem;
	}

	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.skeleton-grid {
		min-height: 200px;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-sm);
		animation: pulse 1.5s infinite;
	}

	@keyframes pulse {
		0%, 100% { opacity: 1; }
		50% { opacity: 0.5; }
	}

	@media (max-width: 1100px) {
		.inventory-main {
			grid-template-columns: 1fr;
		}
	}
</style>
