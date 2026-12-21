<script lang="ts">
	import { onDestroy } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import StateBadge from '#lib/components/shared/StateBadge.svelte';
	import { architectureStore, StaleVersionError } from '#lib/stores/architecture-store.svelte.ts';
	import {
		KNOWN_ARCHITECTURE_ENVIRONMENTS,
		type Architecture
	} from '#lib/bff/architectures.ts';

	interface Props {
		architecture: Architecture;
		onUpdated: (next: Architecture) => void;
		onStaleVersion: (architectureId: string) => void;
	}

	let { architecture, onUpdated, onStaleVersion }: Props = $props();

	let editing = $state(false);
	let saving = $state(false);
	// Component-local drafts survive stale-version reloads (M5) but are reset
	// when the route moves to a different architecture id.
	let draftDisplayName = $state('');
	let draftDescription = $state('');
	let draftEnvironment = $state('');
	let draftsDirty = $state(false);
	let editingId = $state<string | null>(null);
	let editingVersion = $state<number | null>(null);
	let metaArchitectureId: string | null = null;
	let saveToken = 0;

	onDestroy(() => {
		saveToken += 1;
	});

	$effect(() => {
		const id = architecture.id;
		if (metaArchitectureId === id) return;
		const first = metaArchitectureId === null;
		metaArchitectureId = id;
		if (first) return;
		saveToken += 1;
		editing = false;
		saving = false;
		draftsDirty = false;
		draftDisplayName = '';
		draftDescription = '';
		draftEnvironment = '';
		editingId = null;
		editingVersion = null;
	});

	$effect(() => {
		if (
			editing &&
			!saving &&
			editingId === architecture.id &&
			editingVersion !== null &&
			architecture.version_number !== editingVersion
		) {
			// External version bump while editing: exit edit mode but keep drafts.
			editing = false;
		}
	});

	function startEdit() {
		if (!draftsDirty) {
			draftDisplayName = architecture.display_name ?? architecture.name;
			draftDescription = architecture.description ?? '';
			draftEnvironment = architecture.environment ?? '';
		}
		editingId = architecture.id;
		editingVersion = architecture.version_number;
		editing = true;
	}

	function markDirty() {
		draftsDirty = true;
	}

	function cancelEdit() {
		editing = false;
		draftsDirty = false;
	}

	async function saveEdit() {
		if (saving) return;
		const targetId = architecture.id;
		const targetVersion = architecture.version_number;
		const token = saveToken;
		saving = true;
		markDirty();
		try {
			const next = await architectureStore.update(
				targetId,
				targetVersion,
				{
					display_name: draftDisplayName.trim(),
					description: draftDescription.trim(),
					environment: draftEnvironment.trim().length > 0 ? draftEnvironment.trim() : null
				}
			);
			if (token !== saveToken || architecture.id !== targetId) return;
			onUpdated(next);
			editing = false;
			draftsDirty = false;
		} catch (err) {
			if (token !== saveToken || architecture.id !== targetId) return;
			if (err instanceof StaleVersionError) {
				// Preserve drafts on conflict (M5); parent renders the stale banner.
				onStaleVersion(targetId);
			}
			// Other errors are already toasted by mutateWithRefresh.
		} finally {
			if (token === saveToken && architecture.id === targetId) saving = false;
		}
	}

	function formatDate(iso: string | null): string {
		if (!iso) return '—';
		try {
			return new Date(iso).toLocaleString();
		} catch {
			return iso;
		}
	}
</script>

<section class="panel" aria-labelledby="meta-heading" data-testid="architecture-meta-panel">
	<header class="panel-header">
		<h2 id="meta-heading" class="panel-title">Metadata</h2>
		{#if !editing}
			<Button variant="secondary" size="sm" onclick={startEdit} ariaLabel="Edit metadata">
				Edit
			</Button>
		{/if}
	</header>

	{#if editing}
		<div class="form" data-testid="architecture-meta-edit-form">
			<div class="field">
				<label for="meta-display-name">Display name</label>
				<input
					id="meta-display-name"
					type="text"
					bind:value={draftDisplayName}
					oninput={markDirty}
					maxlength="128"
					required
				/>
			</div>
			<div class="field">
				<label for="meta-description">Description</label>
				<textarea
					id="meta-description"
					bind:value={draftDescription}
					oninput={markDirty}
					rows="3"
					maxlength="1024"
				></textarea>
			</div>
			<div class="field">
				<label for="meta-environment">Environment</label>
				<select id="meta-environment" bind:value={draftEnvironment} onchange={markDirty}>
					<option value="">— none —</option>
					{#each KNOWN_ARCHITECTURE_ENVIRONMENTS as env (env)}
						<option value={env}>{env}</option>
					{/each}
					{#if draftEnvironment && !KNOWN_ARCHITECTURE_ENVIRONMENTS.includes(draftEnvironment as (typeof KNOWN_ARCHITECTURE_ENVIRONMENTS)[number])}
						<option value={draftEnvironment}>{draftEnvironment}</option>
					{/if}
				</select>
			</div>
			<div class="actions">
				<Button variant="secondary" size="sm" onclick={cancelEdit}>Cancel</Button>
				<Button
					variant="primary"
					size="sm"
					loading={saving}
					onclick={saveEdit}
					ariaLabel="Save metadata"
				>
					Save
				</Button>
			</div>
		</div>
	{:else}
		<dl class="meta-grid">
			<div class="meta-row">
				<dt>Name</dt>
				<dd data-testid="meta-name">{architecture.display_name ?? architecture.name}</dd>
			</div>
			<div class="meta-row">
				<dt>Slug</dt>
				<dd data-testid="meta-slug">{architecture.name}</dd>
			</div>
			<div class="meta-row">
				<dt>Description</dt>
				<dd data-testid="meta-description">{architecture.description ?? '—'}</dd>
			</div>
			<div class="meta-row">
				<dt>Environment</dt>
				<dd data-testid="meta-environment">{architecture.environment ?? '—'}</dd>
			</div>
			<div class="meta-row">
				<dt>Status</dt>
				<dd data-testid="meta-status"><StateBadge label={architecture.status} /></dd>
			</div>
			<div class="meta-row">
				<dt>Version</dt>
				<dd data-testid="meta-version">{architecture.version_number}</dd>
			</div>
			<div class="meta-row">
				<dt>Created</dt>
				<dd>{formatDate(architecture.created_at)}</dd>
			</div>
			<div class="meta-row">
				<dt>Updated</dt>
				<dd>{formatDate(architecture.updated_at)}</dd>
			</div>
		</dl>
	{/if}
</section>

<style>
	.panel {
		display: flex;
		flex-direction: column;
		gap: 0.45rem;
		padding: 0.55rem 0.65rem;
		background: var(--shell-surface);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
	}

	.panel-header {
		display: flex;
		justify-content: space-between;
		align-items: center;
		gap: 0.5rem;
	}

	.panel-title {
		font-size: var(--chv-text-sm);
		font-weight: 600;
		margin: 0;
		color: var(--shell-text);
	}

	.meta-grid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 180px), 1fr));
		gap: 0.3rem 0.75rem;
		margin: 0;
	}

	.meta-row {
		display: grid;
		display: flex;
		flex-direction: column;
		gap: 0.1rem;
		font-size: var(--chv-text-xs);
	}

	.meta-row dt {
		color: var(--shell-text-muted);
		font-weight: 500;
	}

	.meta-row dd {
		margin: 0;
		color: var(--shell-text);
		word-break: break-word;
	}

	.form {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.field label {
		font-size: var(--chv-text-xs);
		font-weight: 600;
		color: var(--chv-color-neutral-700);
	}

	.field input,
	.field textarea,
	.field select {
		padding: 0.5rem 0.65rem;
		font-size: var(--chv-text-sm);
		border: 1px solid var(--chv-color-neutral-300);
		border-radius: var(--radius-xs);
		background: var(--bg-surface);
		color: var(--chv-color-neutral-900);
		font-family: inherit;
	}

	.field input:focus,
	.field textarea:focus,
	.field select:focus {
		outline: 2px solid var(--color-primary);
		outline-offset: 1px;
		border-color: var(--color-primary);
	}

	.actions {
		display: flex;
		gap: 0.5rem;
		justify-content: flex-end;
	}
</style>
