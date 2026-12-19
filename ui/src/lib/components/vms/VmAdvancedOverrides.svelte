<script lang="ts">
	import { tick } from 'svelte';
	import {
		HYPERVISOR_OVERRIDE_DEFINITIONS,
		effectiveOverride,
		inheritedOverrideValue,
		type HypervisorSettingsState,
		type OverrideMap,
		type OverrideValue
	} from '#lib/webui/vm-provisioning.ts';

	interface Props {
		advancedOpen: boolean;
		hvOverrides: OverrideMap;
		vsockEnabled: boolean;
		settingsState: HypervisorSettingsState;
		errors: Record<string, string>;
		submitting: boolean;
		onRetry?: () => void;
	}

	let {
		advancedOpen = $bindable(),
		hvOverrides = $bindable(),
		vsockEnabled = $bindable(),
		settingsState,
		errors,
		submitting,
		onRetry
	}: Props = $props();

	function setOverride(key: string, value: OverrideValue) {
		hvOverrides = { ...hvOverrides, [key]: value };
	}

	function inheritedLabel(key: string): string {
		if (settingsState.status !== 'ready' || !settingsState.settings) return 'unavailable';
		const value = inheritedOverrideValue(settingsState.settings, key);
		if (value === undefined) return 'not set';
		if (value === true) return 'On';
		if (value === false) return 'Off';
		return value.trim() === '' ? 'not set' : value;
	}

	function sourceLabel(source: 'instance' | 'global' | 'unavailable'): string {
		if (source === 'instance') return 'instance override';
		if (source === 'global') return 'inherited global';
		return 'inherited value unavailable';
	}

	const errorEntries = $derived(
		Object.entries(errors).filter((entry): entry is [string, string] => Boolean(entry[1]))
	);

	async function reviewAdvancedErrors() {
		advancedOpen = true;
		await tick();
		const firstKey = errorEntries[0]?.[0];
		if (firstKey) document.getElementById(`override-${firstKey}`)?.focus();
	}
</script>

<div class="pt-2">
	<button
		type="button"
		id="advanced-options-toggle"
		onclick={() => (advancedOpen = !advancedOpen)}
		class="flex items-center gap-2 text-sm font-medium text-primary hover:text-primary/80 transition-colors"
		disabled={submitting}
		aria-expanded={advancedOpen}
		aria-describedby={!advancedOpen && errorEntries.length > 0 ? 'advanced-overrides-error-summary' : undefined}
	>
		<span>Advanced options — Hypervisor overrides (expert)</span>
		{#if advancedOpen}
			<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m18 15-6-6-6 6"/></svg>
		{:else}
			<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>
		{/if}
	</button>

	{#if !advancedOpen && errorEntries.length > 0}
		<div
			id="advanced-overrides-error-summary"
			class="mt-2 rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
			role="alert"
		>
			<p class="font-medium">Advanced options need attention before continuing:</p>
			<ul class="mt-1 list-disc pl-4">
				{#each errorEntries as [key, message]}
					<li data-override-error-summary={key}>{message}</li>
				{/each}
			</ul>
			<button type="button" class="mt-1 underline font-medium" onclick={reviewAdvancedErrors}>
				Review advanced options
			</button>
		</div>
	{/if}

	{#if advancedOpen}
		<div class="mt-3 space-y-3 rounded-sm border border-line bg-chrome/40 p-3">
			<p class="text-xs text-muted">
				Supported hypervisor settings only. Leave a control on Inherit global to use the
				effective global value; an instance override applies only to this instance.
			</p>

			{#if settingsState.status === 'loading' || settingsState.status === 'idle'}
				<p class="text-xs text-muted" role="status">Loading inherited global hypervisor settings…</p>
			{:else if settingsState.status === 'error'}
				<div class="rounded-sm border border-warning/30 bg-warning/10 p-2 text-xs text-warning" role="alert">
					<p>Inherited hypervisor settings could not be loaded: {settingsState.error}. You can still configure instance overrides, but inherited values are unavailable until this succeeds.</p>
					<div class="mt-1 flex gap-3">
						{#if onRetry}
							<button type="button" class="underline" onclick={onRetry}>Retry settings</button>
						{/if}
						<a class="underline" href="/settings/hypervisor" target="_blank" rel="noopener">Open hypervisor settings</a>
					</div>
				</div>
			{:else if !settingsState.settings}
				<p class="text-xs text-warning">No inherited hypervisor settings were returned; effective inherited values are unavailable.</p>
			{:else}
				<p class="text-xs text-muted">
					Inherited from global hypervisor settings{settingsState.profileId ? ` (profile ${settingsState.profileId})` : ''}.
				</p>
			{/if}

			<div class="border-b border-line pb-3">
				<div class="flex items-center justify-between gap-3">
					<span class="text-sm text-ink">Vsock monitoring transport</span>
					<input
						type="checkbox"
						checked={vsockEnabled}
						onchange={(event) => (vsockEnabled = event.currentTarget.checked)}
						class="h-4 w-4"
						disabled={submitting}
						aria-label="Vsock monitoring transport"
					/>
				</div>
				<p class="text-xs text-muted">
					Effective: {vsockEnabled ? 'On' : 'Off'} (instance setting). Attaches a virtio-vsock device for guest monitoring without a management network.
				</p>
			</div>

			{#each HYPERVISOR_OVERRIDE_DEFINITIONS as item}
				{@const current = hvOverrides[item.key]}
				{@const effective = effectiveOverride(settingsState.settings, hvOverrides, item.key)}
				<div class="space-y-1">
					<div class="flex items-center justify-between gap-3">
						<label class="text-sm text-ink" for={`override-${item.key}`}>{item.label}</label>
						{#if item.kind === 'boolean'}
							<select
								id={`override-${item.key}`}
								value={current === undefined ? '' : String(current)}
								onchange={(event) => {
									const value = event.currentTarget.value;
									setOverride(item.key, value === '' ? undefined : value === 'true');
								}}
								class="h-8 rounded-sm border border-(--content-control-border) bg-(--content-surface) px-2 py-1 text-sm"
								disabled={submitting}
								aria-invalid={Boolean(errors[item.key])}
								aria-describedby={errors[item.key] ? `override-error-${item.key}` : undefined}
							>
								<option value="">Inherit global ({inheritedLabel(item.key)})</option>
								<option value="true">On</option>
								<option value="false">Off</option>
							</select>
						{:else if item.kind === 'select'}
							<select
								id={`override-${item.key}`}
								value={current === undefined ? '' : String(current)}
								onchange={(event) => {
									const value = event.currentTarget.value;
									setOverride(item.key, value === '' ? undefined : value);
								}}
								class="h-8 rounded-sm border border-(--content-control-border) bg-(--content-surface) px-2 py-1 text-sm"
								disabled={submitting}
								aria-invalid={Boolean(errors[item.key])}
								aria-describedby={errors[item.key] ? `override-error-${item.key}` : undefined}
							>
								<option value="">Inherit global ({inheritedLabel(item.key)})</option>
								{#each item.options ?? [] as option}
									<option value={option}>{option}</option>
								{/each}
							</select>
						{:else}
							<input
								id={`override-${item.key}`}
								type="text"
								value={String(current ?? '')}
								oninput={(event) => {
									const value = event.currentTarget.value;
									setOverride(item.key, value.trim() === '' ? undefined : value.trim());
								}}
								placeholder={`Inherit global (${inheritedLabel(item.key)})`}
								class="h-8 w-56 rounded-sm border border-(--content-control-border) bg-(--content-surface) px-2 py-1 text-sm"
								disabled={submitting}
								aria-invalid={Boolean(errors[item.key])}
								aria-describedby={errors[item.key] ? `override-error-${item.key}` : undefined}
							/>
						{/if}
					</div>
					<p class="text-xs text-muted">
						Effective: {effective.display} ({sourceLabel(effective.source)}). {item.consequence}
					</p>
					{#if errors[item.key]}
						<p id={`override-error-${item.key}`} class="text-xs text-danger" role="alert">{errors[item.key]}</p>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
</div>
