<script lang="ts">
	import FormField from '../shared/FormField.svelte';
	import Input from '../primitives/Input.svelte';
	import { importImage } from '#lib/bff/images.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';

	interface Props {
		onSuccess?: () => void;
		onCancel?: () => void;
		busy?: boolean;
	}

	let { onSuccess, onCancel, busy = $bindable(false) }: Props = $props();

	let name = $state('');
	let sourceUrl = $state('');
	let checksum = $state('');
	let osFamily = $state('linux');
	let architecture = $state('x86_64');
	let formError = $state('');

	async function handleSubmit(event?: SubmitEvent) {
		event?.preventDefault();
		if (busy) return;
		formError = '';
		if (!name.trim()) {
			formError = 'Name is required';
			return;
		}
		if (!sourceUrl.trim()) {
			formError = 'Source URL or source path is required';
			return;
		}

		busy = true;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(
				() =>
					importImage(
						{
							name: name.trim(),
							source_url: sourceUrl.trim(),
							checksum: checksum.trim() || undefined,
							os: osFamily,
							architecture,
							format: 'qcow2'
						},
						token
					),
				{
					patterns: ['images:'],
					successMessage: 'Image metadata registered (no bytes transferred)',
					errorMessage: 'Could not register image metadata'
				}
			);
			busy = false;
			onSuccess?.();
		} catch (err) {
			const message = err instanceof Error ? err.message : 'Could not register image metadata';
			const code =
				err && typeof err === 'object' && 'code' in err
					? String((err as { code?: unknown }).code ?? '')
					: '';
			formError = code ? `${message} [${code}]` : message;
		} finally {
			busy = false;
		}
	}
</script>

<form
	id="panel-image-admin"
	onsubmit={handleSubmit}
	class="space-y-4"
	aria-label="Advanced admin image registration"
>
	<p class="text-xs text-muted">
		Advanced / admin registration stores metadata only; it does not upload or verify bytes.
		Use this for a remote URL or a source path that already exists on a node. For a local
		qcow2 file, use the Upload qcow2 tab instead.
	</p>

	{#if formError}
		<div class="error-banner" role="alert">{formError}</div>
	{/if}

	<FormField label="Name" required>
		<Input bind:value={name} placeholder="ubuntu-22.04" disabled={busy} />
	</FormField>

	<FormField label="Source URL or path" required helper="Remote URL or existing source path (metadata only).">
		<Input
			bind:value={sourceUrl}
			placeholder="https://cloud-images.ubuntu.com/..."
			disabled={busy}
		/>
	</FormField>

	<FormField label="Checksum" helper="sha256:hash (optional)">
		<Input bind:value={checksum} placeholder="sha256:abc123..." disabled={busy} />
	</FormField>

	<div class="grid grid-cols-2 gap-4">
		<FormField label="OS family">
			<select
				bind:value={osFamily}
				disabled={busy}
				class="w-full border border-(--content-control-border) bg-(--content-surface) text-(--content-text) rounded-sm px-3 py-2 text-sm"
			>
				<option value="linux">Linux</option>
			</select>
		</FormField>
		<FormField label="Architecture">
			<select
				bind:value={architecture}
				disabled={busy}
				class="w-full border border-(--content-control-border) bg-(--content-surface) text-(--content-text) rounded-sm px-3 py-2 text-sm"
			>
				<option value="x86_64">x86_64</option>
				<option value="aarch64">aarch64</option>
			</select>
		</FormField>
	</div>

	<div class="flex justify-end gap-2 pt-2">
		<button
			type="button"
			onclick={() => onCancel?.()}
			disabled={busy}
			class="button-secondary px-4 py-2 rounded-sm text-sm">Cancel</button
		>
		<button type="submit" disabled={busy} class="button-primary px-4 py-2 rounded-sm text-sm">
			{busy ? 'Registering…' : 'Register metadata'}
		</button>
	</div>
</form>

<style>
	.error-banner {
		background: var(--status-failed-bg);
		border: 1px solid var(--status-failed-text);
		color: var(--status-failed-text);
		padding: 12px;
		border-radius: 4px;
	}
</style>
