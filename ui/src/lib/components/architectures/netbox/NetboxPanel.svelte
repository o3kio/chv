<script lang="ts">
	import { onDestroy } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import NetboxConfigForm from './NetboxConfigForm.svelte';
	import NetboxDryRunTable from './NetboxDryRunTable.svelte';
	import NetboxRunHistory from './NetboxRunHistory.svelte';
	import NetboxExportButton from './NetboxExportButton.svelte';
	import NetboxErrorBanner from './NetboxErrorBanner.svelte';
	import { netboxDryRunErrorText, netboxExportErrorText, netboxRetryErrorText } from './types.ts';
	import {
		architectureNetboxStore,
		type NetboxConfigDraft
	} from '#lib/stores/architecture-netbox-store.svelte.ts';
	import { StaleVersionError } from '#lib/stores/architecture-store.svelte.ts';
	import type { Architecture } from '#lib/bff/architectures.ts';

	/**
	 * NetBox projection tab body: config form + dry-run section + run
	 * history, composing the subcomponents. All BFF interaction lives in
	 * the netbox store; this panel only wires callbacks and renders
	 * state (mirrors DriftReportPanel's lazy-load-on-activation shape —
	 * the page only mounts the active tab branch, so first activation
	 * equals first mount).
	 *
	 * `onStaleVersion` re-raises the page's existing stale-version
	 * banner when a config save hits a 409 `PLAN_EXPIRED` conflict.
	 */

	interface Props {
		architecture: Architecture;
		/** Receives the architecture id captured when the save started. */
		onStaleVersion: (architectureId: string) => void;
	}

	let { architecture, onStaleVersion }: Props = $props();

	let savingConfig = $state(false);
	let deletingConfig = $state(false);
	let lifecycle = 0;
	let lastLoadedId: string | null = null;
	// Local mirror of the architecture id this panel has reset/loaded for.
	// Derived state stays empty/loading until it matches so a freshly mounted
	// panel can never flash the previous architecture's singleton state.
	let activeId = $state<string | null>(null);

	onDestroy(() => {
		lifecycle += 1;
	});

	// Lazy-load on every activation, keyed on the architecture id. Always
	// reset first (even on a fresh mount, where lastLoadedId is null) so the
	// singleton store can never flash another architecture's config/runs.
	$effect(() => {
		const id = architecture.id;
		if (!id || id === lastLoadedId) return;
		lifecycle += 1;
		savingConfig = false;
		deletingConfig = false;
		lastLoadedId = id;
		activeId = id;
		architectureNetboxStore.reset();
		void architectureNetboxStore.loadConfig(id);
		void architectureNetboxStore.loadRuns(id);
	});

	const currentForId = $derived(activeId === architecture.id);
	const config = $derived(currentForId ? architectureNetboxStore.config : null);
	const configLoading = $derived(!currentForId || architectureNetboxStore.configLoading);
	const configError = $derived(currentForId ? architectureNetboxStore.configError : null);
	const saveError = $derived(currentForId ? architectureNetboxStore.saveError : null);
	const dryRunPlan = $derived(currentForId ? architectureNetboxStore.dryRunPlan : null);
	const dryRunLoading = $derived(currentForId && architectureNetboxStore.dryRunLoading);
	const dryRunError = $derived(currentForId ? architectureNetboxStore.dryRunError : null);
	const runs = $derived(currentForId ? architectureNetboxStore.runs : []);
	const runsLoading = $derived(!currentForId || architectureNetboxStore.runsLoading);
	const runsError = $derived(currentForId ? architectureNetboxStore.runsError : null);
	const currentRun = $derived(currentForId ? architectureNetboxStore.currentRun : null);
	const runLoading = $derived(currentForId && architectureNetboxStore.runLoading);
	const exporting = $derived(currentForId && architectureNetboxStore.exporting);
	const exportError = $derived(currentForId ? architectureNetboxStore.exportError : null);
	const retrying = $derived(currentForId && architectureNetboxStore.retrying);
	const retryError = $derived(currentForId ? architectureNetboxStore.retryError : null);

	function isCurrent(token: number, id: string): boolean {
		return token === lifecycle && architecture.id === id;
	}

	async function handleSaveConfig(draft: NetboxConfigDraft) {
		const id = architecture.id;
		const version = architecture.version_number;
		const token = lifecycle;
		savingConfig = true;
		try {
			await architectureNetboxStore.saveConfig(id, version, draft);
		} catch (err) {
			// A deferred conflict from A must never raise B's stale banner.
			if (!isCurrent(token, id)) throw err;
			if (err instanceof StaleVersionError) {
				// Raise the page's banner; rethrow so the form keeps the
				// operator's drafts (minus the cleared token).
				onStaleVersion(id);
			}
			// Every other failure has already been toasted by
			// mutateWithRefresh.
			throw err;
		} finally {
			if (isCurrent(token, id)) savingConfig = false;
		}
	}

	async function handleDeleteConfig() {
		const id = architecture.id;
		const token = lifecycle;
		deletingConfig = true;
		try {
			await architectureNetboxStore.deleteConfig(id);
		} catch {
			// Toasted by mutateWithRefresh.
		} finally {
			if (isCurrent(token, id)) deletingConfig = false;
		}
	}

	async function handleDryRun() {
		await architectureNetboxStore.runDryRun(architecture.id);
	}

	async function handleExport() {
		await architectureNetboxStore.exportNow(architecture.id);
	}

	function handleSelectRun(runId: string) {
		void architectureNetboxStore.loadRun(architecture.id, runId);
	}

	async function handleRetry(runId: string) {
		try {
			await architectureNetboxStore.retryRun(architecture.id, runId);
		} catch {
			// PROJECTION_RUN_NOT_RETRYABLE / NETBOX_RUN_ACTIVE (or
			// transport) — toasted by mutateWithRefresh and surfaced
			// inline by the retry banner below; the history keeps the
			// failed row.
		}
	}
</script>

<section class="panel" aria-label="NetBox projection" data-testid="netbox-panel">
	<header class="panel-header">
		<div class="header-left">
			<h2 class="panel-title">NetBox projection</h2>
			<span class="panel-sub">
				Projects the most recently <strong>applied</strong> topology into NetBox as a
				downstream, idempotent copy.
			</span>
		</div>
		<div class="header-right">
			<NetboxExportButton
				architectureName={architecture.display_name ?? architecture.name}
				environment={architecture.environment}
				exporting={exporting}
				disabled={!config}
				onExport={handleExport}
			/>
		</div>
	</header>

	{#if exportError}
		<NetboxErrorBanner
			heading="Export failed."
			message={netboxExportErrorText(exportError)}
			testId="netbox-export-error"
			code={exportError.code}
		/>
	{/if}

	<section class="section" aria-labelledby="netbox-config-heading">
		<h3 id="netbox-config-heading" class="section-title">Configuration</h3>
		{#if configLoading && !config}
			<div class="hint" role="status" data-testid="netbox-config-loading">Loading NetBox config…</div>
		{:else}
			{#if configError}
				<NetboxErrorBanner
					heading="Could not load NetBox config."
					message={configError}
					testId="netbox-config-error-banner"
				/>
			{/if}
			{#if saveError}
				<NetboxErrorBanner
					heading="Could not save NetBox config."
					message={saveError.message}
					testId="netbox-save-error"
					code={saveError.code}
				/>
			{/if}
			{#key architecture.id}
				<NetboxConfigForm
					architectureId={architecture.id}
					{config}
					expectedVersion={architecture.version_number}
					saving={savingConfig}
					deleting={deletingConfig}
					onSave={handleSaveConfig}
					onDelete={handleDeleteConfig}
				/>
			{/key}
		{/if}
	</section>

	<section class="section" aria-labelledby="netbox-dry-run-heading">
		<div class="section-header">
			<h3 id="netbox-dry-run-heading" class="section-title">Dry run</h3>
			<Button
				variant="secondary"
				size="sm"
				onclick={handleDryRun}
				loading={dryRunLoading}
				disabled={!config}
				data-testid="netbox-dry-run-button"
				ariaLabel={dryRunLoading ? 'Computing…' : 'Run dry-run'}
			>
				{dryRunLoading ? 'Computing…' : 'Run dry-run'}
			</Button>
		</div>
		{#if !config}
			<p class="hint" data-testid="netbox-dry-run-needs-config">
				Save a NetBox config above before running a dry-run.
			</p>
		{:else if dryRunError}
			<NetboxErrorBanner
				heading="Dry-run failed."
				message={netboxDryRunErrorText(dryRunError)}
				testId="netbox-dry-run-error-banner"
				code={dryRunError.code}
			/>
		{:else if dryRunPlan}
			<NetboxDryRunTable plan={dryRunPlan} />
		{:else}
			<p class="hint" data-testid="netbox-dry-run-empty">
				Compute the plan to preview exactly what an export would create, update, or skip —
				no writes are made.
			</p>
		{/if}
	</section>

	<section class="section" aria-labelledby="netbox-runs-heading">
		<h3 id="netbox-runs-heading" class="section-title">Run history</h3>
		{#if runsError}
			<NetboxErrorBanner
				heading="Could not load run history."
				message={runsError}
				testId="netbox-runs-error-banner"
			/>
		{/if}
		{#if retryError}
			<NetboxErrorBanner
				heading="Retry failed."
				message={netboxRetryErrorText(retryError)}
				testId="netbox-retry-error"
				code={retryError.code}
			/>
		{/if}
		<NetboxRunHistory
			{runs}
			loading={runsLoading}
			{currentRun}
			{runLoading}
			{retrying}
			onSelectRun={handleSelectRun}
			onRetry={handleRetry}
		/>
	</section>
</section>

<style>
	.panel { display: flex; flex-direction: column; gap: 1rem; padding: 1rem; background: var(--bg-surface); border: 1px solid var(--chv-color-neutral-200); border-radius: var(--radius-sm); }
	.panel-header { display: flex; justify-content: space-between; align-items: flex-start; gap: 0.75rem; flex-wrap: wrap; }
	.header-left { display: flex; flex-direction: column; gap: 0.25rem; }
	.header-right { display: flex; align-items: center; gap: 0.5rem; }
	.panel-title { font-size: var(--chv-text-sm); font-weight: 700; margin: 0; color: var(--chv-color-neutral-700); text-transform: uppercase; letter-spacing: 0.04em; }
	.panel-sub { font-size: 12px; color: var(--chv-color-neutral-500); }
	.section { display: flex; flex-direction: column; gap: 0.6rem; padding-top: 0.75rem; border-top: 1px solid var(--chv-color-neutral-200); }
	.section-header { display: flex; justify-content: space-between; align-items: center; gap: 0.5rem; flex-wrap: wrap; }
	.section-title { margin: 0; font-size: var(--chv-text-sm); font-weight: 700; color: var(--chv-color-neutral-700); }
	.hint { margin: 0; font-size: 12px; color: var(--chv-color-neutral-500); }
</style>
