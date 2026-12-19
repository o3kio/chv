<script lang="ts">
	import { onMount } from 'svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import { createAPIClient, getStoredToken } from '#lib/api/client.ts';
	import type { CloudInitTemplate } from '#lib/api/types.ts';

	interface Props {
		cloudInitTemplateId: string;
		cloudInitVars: Record<string, string>;
		customUserData: string;
		useCustomUserData: boolean;
		customUserDataError?: string;
		submitting: boolean;
		renderedPreview?: string;
		previewError?: string;
		previewLoading?: boolean;
		reviewedPayload?: string;
	}

	let {
		cloudInitTemplateId = $bindable(),
		cloudInitVars = $bindable(),
		customUserData = $bindable(),
		useCustomUserData = $bindable(),
		customUserDataError,
		submitting,
		renderedPreview = $bindable(''),
		previewError = $bindable(''),
		previewLoading = $bindable(false),
		reviewedPayload
	}: Props = $props();

	const client = createAPIClient({ token: getStoredToken() ?? undefined });
	let cloudInitTemplates = $state<CloudInitTemplate[]>([]);
	let loadingTemplates = $state(true);
	let templatesError = $state('');
	let loadRequest = 0;
	let previewRequest = 0;
	let previewNonce = $state(0);
	let showPreview = $state(false);

	onMount(() => {
		void loadCloudInitTemplates();
	});

	async function loadCloudInitTemplates() {
		const request = ++loadRequest;
		loadingTemplates = true;
		templatesError = '';
		try {
			const templates = await client.listCloudInitTemplates();
			if (request !== loadRequest) return;
			cloudInitTemplates = Array.isArray(templates) ? templates : [];
		} catch (error) {
			if (request !== loadRequest) return;
			templatesError = error instanceof Error && error.message ? error.message : 'request failed';
			cloudInitTemplates = [];
		} finally {
			if (request === loadRequest) loadingTemplates = false;
		}
	}

	const selectedCloudInitTemplate = $derived(
		cloudInitTemplates.find((item) => item.id === cloudInitTemplateId)
	);

	$effect(() => {
		if (!cloudInitTemplateId && Object.keys(cloudInitVars).length > 0) {
			cloudInitVars = {};
		}
	});

	$effect(() => {
		if (useCustomUserData || !cloudInitTemplateId) {
			previewRequest += 1;
			previewLoading = false;
			previewError = '';
			renderedPreview = useCustomUserData ? customUserData : '';
			return;
		}
		const selectedId = cloudInitTemplateId;
		const variables = cloudInitVars;
		previewNonce;
		const request = ++previewRequest;
		previewLoading = true;
		previewError = '';
		renderedPreview = '';
		void renderPreview(request, selectedId, variables);
	});

	async function renderPreview(
		request: number,
		templateId: string,
		variables: Record<string, string>
	) {
		try {
			const result = await client.renderCloudInitTemplate(templateId, { variables });
			if (request !== previewRequest) return;
			renderedPreview = result.rendered ?? '';
			previewLoading = false;
		} catch (error) {
			if (request !== previewRequest) return;
			renderedPreview = '';
			previewError =
				error instanceof Error && error.message
					? error.message
					: 'Could not render template preview.';
			previewLoading = false;
		}
	}
</script>

<div class="border-t border-line pt-4">
	<h3 class="text-sm font-semibold text-ink mb-3">Cloud-init configuration</h3>
	<p class="text-xs text-muted mb-3">
		Cloud-init values, variables, and previews stay in this browser tab's memory only and are
		not written to browser storage, URLs, or logs.
	</p>
	<div class="flex gap-4 mb-4">
		<label class="flex items-center gap-2 cursor-pointer">
			<input type="radio" bind:group={useCustomUserData} value={false} disabled={submitting} class="text-primary" />
			<span class="text-sm text-ink">Use template</span>
		</label>
		<label class="flex items-center gap-2 cursor-pointer">
			<input type="radio" bind:group={useCustomUserData} value={true} disabled={submitting} class="text-primary" />
			<span class="text-sm text-ink">Custom user data</span>
		</label>
	</div>

	{#if !useCustomUserData}
		{#if loadingTemplates}
			<p class="text-sm text-muted" role="status">Loading cloud-init templates…</p>
		{:else if templatesError}
			<div class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
				<p>Cloud-init templates could not be loaded: {templatesError}</p>
				<div class="mt-1 flex gap-3 text-xs">
					<button type="button" class="underline" onclick={loadCloudInitTemplates}>Retry templates</button>
					<a href="/templates" class="underline" target="_blank" rel="noopener">Open Templates</a>
				</div>
			</div>
		{:else if cloudInitTemplates.length === 0}
			<div class="rounded-sm border border-warning/30 bg-warning/10 px-3 py-2 text-sm text-warning" role="status">
				<p>No cloud-init templates are available. Use Custom user data, or create a cloud-init script and retry.</p>
				<div class="mt-1 flex gap-3 text-xs">
					<button type="button" class="underline" onclick={loadCloudInitTemplates}>Retry templates</button>
					<a href="/templates" class="underline" target="_blank" rel="noopener">Open Templates</a>
				</div>
			</div>
		{:else}
			<FormField label="Cloud-init template" labelFor="cloudinit-template">
				<select
					id="cloudinit-template"
					bind:value={cloudInitTemplateId}
					class="h-9 w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm"
					disabled={submitting}
				>
					<option value="">Select a template…</option>
					{#each cloudInitTemplates as cit}
						<option value={cit.id}>{cit.name}</option>
					{/each}
				</select>
			</FormField>
			{#if selectedCloudInitTemplate && selectedCloudInitTemplate.variables.length > 0}
				<div class="mt-4 space-y-3">
					<h4 class="text-xs font-medium text-muted uppercase tracking-wide">Template Variables</h4>
					{#each selectedCloudInitTemplate.variables as varName}
						<FormField label={varName} labelFor={`var-${varName}`}>
							<Input
								id={`var-${varName}`}
								value={cloudInitVars[varName] || ''}
								oninput={(event) => {
									cloudInitVars = { ...cloudInitVars, [varName]: event.currentTarget.value };
								}}
								placeholder={`Enter ${varName}…`}
								disabled={submitting}
							/>
						</FormField>
					{/each}
				</div>
			{/if}
			{#if cloudInitTemplateId}
				<div class="mt-4">
					<h4 class="text-xs font-medium text-muted uppercase tracking-wide">
						Exact cloud-init script to be submitted
					</h4>
					{#if previewLoading}
						<p class="mt-2 text-xs text-muted" role="status">Rendering selected cloud-init template…</p>
					{:else if previewError}
						<div class="mt-2 rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
							<p>Could not render selected cloud-init template: {previewError}</p>
							<button type="button" class="mt-1 underline" onclick={() => (previewNonce += 1)}>
								Retry preview
							</button>
						</div>
					{:else}
						<pre
							data-testid="exact-cloud-init-payload"
							class="mt-2 rounded-sm bg-(--sidebar-bg) text-(--sidebar-text) p-4 overflow-auto max-h-64 text-xs font-mono whitespace-pre-wrap"
						>{renderedPreview || '(empty cloud-config script)'}</pre>
					{/if}
				</div>
			{/if}
		{/if}
	{:else}
		<FormField
			label="Custom user data"
			helper="Raw cloud-config YAML. Replaces template cloud-init for this instance."
			labelFor="custom-userdata"
			error={customUserDataError}
		>
			<textarea
				id="custom-userdata"
				bind:value={customUserData}
				placeholder="#cloud-config"
				class="w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 font-mono text-sm focus:border-primary focus:outline-hidden focus:ring-2 focus:ring-primary/20"
				rows={8}
				disabled={submitting}
				aria-invalid={Boolean(customUserDataError)}
				aria-describedby={customUserDataError ? 'custom-userdata-error' : undefined}
			></textarea>
		</FormField>
	{/if}

	<div class="mt-4">
		<button
			type="button"
			onclick={() => (showPreview = !showPreview)}
			class="text-sm text-primary hover:text-primary/80 font-medium"
		>
			{showPreview ? 'Hide preview' : 'Show preview'}
		</button>
		{#if showPreview}
			{#if previewError}
				<p class="mt-2 text-xs text-danger" role="alert">{previewError}</p>
			{/if}
			<div class="mt-2 rounded-sm bg-(--sidebar-bg) text-(--sidebar-text) p-4 overflow-auto max-h-64">
				<pre class="text-xs text-neutral-300 font-mono whitespace-pre-wrap">{reviewedPayload ?? (renderedPreview || customUserData || '# No configuration')}</pre>
			</div>
		{/if}
	</div>
</div>
