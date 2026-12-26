<script lang="ts">
	import { tick } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import VmDetailActions from '#lib/components/vms/VmDetailActions.svelte';
	import VmDetailNmiDialog from '#lib/components/vms/VmDetailNmiDialog.svelte';
	import VmMetadataEditDialog from '#lib/components/vms/VmMetadataEditDialog.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { updateVmMetadata } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';
	import { buildRenameRequest, MAX_VM_DISPLAY_NAME_CHARS } from '#lib/webui/vm-metadata.ts';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import { Pencil } from 'lucide-svelte';

	interface Props {
		vmId?: string;
		title: string;
		eyebrow: string;
		statusLabel: string;
		statusValue: string | null;
		statusSource: string;
		tone: ShellTone;
		parentLabel: string;
		parentHref: string;
		instanceActions: InstanceActionDefinition[];
		onAction: (actionId: string) => void;
		description?: string | null;
		labels?: Record<string, string>;
		desiredGeneration?: unknown;
		canEditMetadata?: boolean;
	}

	let {
		vmId = '',
		title,
		eyebrow,
		statusLabel,
		statusValue,
		statusSource,
		tone,
		parentLabel,
		parentHref,
		instanceActions,
		onAction,
		description = null,
		labels = {},
		desiredGeneration,
		canEditMetadata = true
	}: Props = $props();

	let renaming = $state(false);
	let renameInput = $state('');
	let renameError = $state('');
	let renamePending = $state(false);
	let renameInputEl = $state<HTMLInputElement | null>(null);
	let metadataDialogOpen = $state(false);
	let nmiDialogOpen = $state(false);

	function handleAction(actionId: string) {
		if (actionId === 'nmi') {
			nmiDialogOpen = true;
			return;
		}
		onAction(actionId);
	}

	const editDisabledReason = $derived(
		canEditMetadata ? undefined : 'Requires operator or admin role'
	);

	async function startRename() {
		if (!vmId || !canEditMetadata || renamePending) return;
		renameInput = title;
		renameError = '';
		renaming = true;
		await tick();
		renameInputEl?.focus();
		renameInputEl?.select();
	}

	function cancelRename() {
		if (renamePending) return;
		renaming = false;
		renameError = '';
	}

	async function submitRename() {
		if (renamePending) return;
		renameError = '';
		const result = buildRenameRequest(vmId, title, renameInput, desiredGeneration);
		if (!result.ok) {
			renameError = result.error;
			return;
		}
		renamePending = true;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(() => updateVmMetadata(result.request, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: `Rename of ${title || vmId} accepted`,
				throwOnRefreshFailure: true,
				operation: vmOperationContext('metadata', { id: vmId, name: title || vmId })
			});
			renaming = false;
		} catch (err) {
			if (isMutationOutcomeError(err)) {
				renameError = err.message;
			} else {
				renameError = err instanceof Error && err.message ? err.message : 'Rename failed';
			}
		} finally {
			renamePending = false;
		}
	}
</script>

<ResourceDetailHeader
	{title}
	{eyebrow}
	{statusLabel}
	statusDomain="power"
	{statusValue}
	{statusSource}
	{tone}
	{parentLabel}
	{parentHref}
	description={description || undefined}
>
	{#snippet titleContent()}
		{#if renaming}
			<form
				class="rename-form"
				onsubmit={(event) => {
					event.preventDefault();
					void submitRename();
				}}
			>
				<input
					bind:this={renameInputEl}
					class="rename-input"
					type="text"
					aria-label="Instance display name"
					maxlength={MAX_VM_DISPLAY_NAME_CHARS}
					value={renameInput}
					oninput={(event) => (renameInput = event.currentTarget.value)}
					onkeydown={(event) => {
						if (event.key === 'Escape') {
							event.preventDefault();
							cancelRename();
						}
					}}
					disabled={renamePending}
				/>
				<Button type="submit" variant="primary" size="sm" loading={renamePending}>
					Save
				</Button>
				<Button
					type="button"
					variant="secondary"
					size="sm"
					disabled={renamePending}
					onclick={cancelRename}
				>
					Cancel
				</Button>
			</form>
			{#if renameError}
				<div class="rename-error" role="alert" data-testid="rename-error">{renameError}</div>
			{/if}
		{:else}
			<div class="title-row">
				<h1 class="text-(length:--chv-text-2xl) font-semibold text-(--shell-text) m-0 leading-tight">
					{title}
				</h1>
				{#if vmId}
					<button
						type="button"
						class="rename-trigger"
						aria-label="Rename instance"
						disabled={!canEditMetadata || renamePending}
						title={editDisabledReason ?? 'Rename instance'}
						onclick={() => void startRename()}
					>
						<Pencil size={12} />
						Rename
					</button>
				{/if}
			</div>
		{/if}
	{/snippet}
	{#snippet actions()}
		{#if vmId}
			<Button
				type="button"
				variant="secondary"
				size="sm"
				disabled={!canEditMetadata || renamePending}
				title={editDisabledReason ?? 'Edit description and labels'}
				onclick={() => (metadataDialogOpen = true)}
			>
				Edit metadata
			</Button>
		{/if}
		<VmDetailActions actions={instanceActions} onAction={handleAction} instanceName={title} />
	{/snippet}
</ResourceDetailHeader>

<VmMetadataEditDialog
	bind:open={metadataDialogOpen}
	{vmId}
	vmName={title}
	{description}
	{labels}
	{desiredGeneration}
/>

<VmDetailNmiDialog bind:open={nmiDialogOpen} {vmId} vmName={title} />

<style>
	.title-row {
		display: flex;
		align-items: baseline;
		gap: 0.5rem;
		min-width: 0;
	}

	.rename-trigger {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		border: 0;
		padding: 0.125rem 0.25rem;
		background: transparent;
		color: var(--shell-text-muted);
		font-size: var(--chv-text-xs);
		cursor: pointer;
		border-radius: var(--radius-xs);
	}

	.rename-trigger:hover:not(:disabled) {
		color: var(--shell-text);
		background: var(--shell-surface-hover);
	}

	.rename-trigger:focus-visible {
		outline: 2px solid var(--shell-accent);
		outline-offset: 1px;
	}

	.rename-trigger:disabled {
		opacity: 0.5;
		cursor: not-allowed;
	}

	.rename-form {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem;
	}

	.rename-input {
		min-width: 12rem;
		padding: 0.25rem 0.5rem;
		font-size: var(--chv-text-lg);
		font-weight: 600;
		color: var(--shell-text);
		background: var(--content-surface);
		border: 1px solid var(--content-control-border);
		border-radius: 0.35rem;
	}

	.rename-input:focus {
		outline: none;
		border-color: var(--shell-accent);
		box-shadow: 0 0 0 2px var(--shell-accent-soft);
	}

	.rename-error {
		margin-top: 0.25rem;
		font-size: var(--chv-text-xs);
		color: var(--color-danger);
	}
</style>
