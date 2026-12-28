<script lang="ts">
	import { onMount } from 'svelte';
	import FormField from '../shared/FormField.svelte';
	import Input from '../primitives/Input.svelte';
	import { uploadImage } from '#lib/bff/images.ts';
	import { listNodes } from '#lib/bff/nodes.ts';
	import { UploadRetryKey, uploadRequestSignature } from './upload-idempotency';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import type { NodeListItem, UploadProgress } from '#lib/bff/types.ts';

	interface Props {
		onSuccess?: () => void;
		onCancel?: () => void;
		busy?: boolean;
	}

	let { onSuccess, onCancel, busy = $bindable(false) }: Props = $props();

	const MAX_UPLOAD_BYTES = 100 * 1024 * 1024 * 1024;
	const NAME_PATTERN = /^[A-Za-z0-9 ._-]{1,64}$/;

	let nodes = $state<NodeListItem[]>([]);
	let nodesLoading = $state(true);
	let nodesError = $state('');
	let nodeId = $state('');
	let name = $state('');
	let osFamily = $state('linux');
	let architecture = $state('x86_64');
	let checksum = $state('');
	let file = $state<File | null>(null);
	let progress = $state<UploadProgress>({ loaded: 0, total: 0, percent: 0 });
	let formError = $state('');
	let abortController: AbortController | null = null;
	const retryKey = new UploadRetryKey();

	const eligibleNodes = $derived(
		nodes.filter((node) => !/removed/i.test(node.state ?? ''))
	);

	onMount(() => {
		void loadNodes();
	});

	async function loadNodes() {
		nodesLoading = true;
		nodesError = '';
		try {
			const res = await listNodes({ page: 1, page_size: 200, filters: {} });
			nodes = res.items ?? [];
			const eligible = nodes.filter((node) => !/removed/i.test(node.state ?? ''));
			if (eligible.length === 1) {
				nodeId = eligible[0].node_id;
			}
		} catch (err) {
			nodesError = err instanceof Error ? err.message : 'Failed to load nodes';
		} finally {
			nodesLoading = false;
		}
	}

	function validate(): string | null {
		const trimmedName = name.trim();
		if (!trimmedName) return 'Name is required';
		if (!NAME_PATTERN.test(trimmedName)) {
			return 'Name must be 1-64 characters using letters, digits, spaces, dot, underscore, or dash';
		}
		if (!nodeId) return 'Select the target node that will receive the image';
		if (!file) return 'Select a qcow2 file to upload';
		if (file.size <= 0) return 'The selected file is empty';
		if (file.size > MAX_UPLOAD_BYTES) {
			return 'The selected file exceeds the 100 GiB per-request upload cap';
		}
		const trimmedSha = checksum.trim();
		if (trimmedSha && !/^(sha256:)?[0-9a-fA-F]{64}$/.test(trimmedSha)) {
			return 'Expected SHA-256 must be 64 hex characters, optionally prefixed with sha256:';
		}
		return null;
	}

	function handleFileChange(event: Event) {
		const target = event.target as HTMLInputElement;
		const selected = target.files?.[0] ?? null;
		file = selected;
		progress = { loaded: 0, total: selected?.size ?? 0, percent: 0 };
		if (selected && !name) {
			name = selected.name.replace(/\.[^.]+$/, '');
		}
	}

	function cancelUpload() {
		abortController?.abort();
	}

	async function handleSubmit(event?: SubmitEvent) {
		event?.preventDefault();
		if (busy) return;
		formError = validate() ?? '';
		if (formError || !file) return;

		const uploadFile = file;
		const uploadName = name.trim();
		const uploadChecksum = checksum.trim() || undefined;
		const idempotencyKey = retryKey.keyFor(
			uploadRequestSignature({
				fileName: uploadFile.name,
				fileSize: uploadFile.size,
				fileLastModified: uploadFile.lastModified,
				name: uploadName,
				nodeId,
				osFamily,
				architecture,
				checksum: uploadChecksum
			})
		);
		const controller = new AbortController();
		abortController = controller;
		busy = true;
		progress = { loaded: 0, total: uploadFile.size, percent: 0 };
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(
				() =>
					uploadImage(
						{
							file: uploadFile,
							name: uploadName,
							node_id: nodeId,
							expected_size_bytes: uploadFile.size,
							expected_sha256: uploadChecksum,
							os: osFamily,
							architecture,
							format: 'qcow2',
							idempotency_key: idempotencyKey
						},
						token,
						{
							signal: controller.signal,
							onProgress: (next) => {
								progress = next;
							}
						}
					),
				{
					patterns: ['images:'],
					successMessage: (result) =>
						`Uploaded image "${result.name}" to node ${result.node_id}`,
					errorMessage: 'Could not upload image'
				}
			);
			retryKey.reset();
			progress = { loaded: uploadFile.size, total: uploadFile.size, percent: 100 };
			busy = false;
			onSuccess?.();
		} catch (err) {
			const message = err instanceof Error ? err.message : 'Could not upload image';
			const code =
				err && typeof err === 'object' && 'code' in err
					? String((err as { code?: unknown }).code ?? '')
					: '';
			formError = code ? `${message} [${code}]` : message;
		} finally {
			abortController = null;
			busy = false;
		}
	}
</script>

<form id="panel-image-upload" onsubmit={handleSubmit} class="space-y-4" aria-label="Upload image">
	<p class="text-xs text-muted">
		The qcow2 bytes are streamed through the control plane to the selected node. The server
		verifies the qcow2 header, exact size, and SHA-256 before publishing.
	</p>

	{#if formError}
		<div class="error-banner" role="alert">{formError}</div>
	{/if}
	{#if nodesError}
		<div class="error-banner" role="alert">Could not load nodes: {nodesError}</div>
	{/if}

	<FormField
		label="Target node"
		labelFor="upload-image-node"
		required
		helper={nodesLoading
			? 'Loading nodes…'
			: eligibleNodes.length === 1
				? 'The only available node is preselected.'
				: 'The uploaded image is stored on this node and can only boot on it.'}
	>
		<select
			id="upload-image-node"
			bind:value={nodeId}
			disabled={busy || nodesLoading || eligibleNodes.length === 0}
			class="w-full border border-(--content-control-border) bg-(--content-surface) text-(--content-text) rounded-sm px-3 py-2 text-sm"
		>
			<option value="">
				{nodesLoading
					? 'Loading nodes…'
					: eligibleNodes.length === 0
						? 'No available nodes'
						: 'Select a node'}
			</option>
			{#each eligibleNodes as node (node.node_id)}
				<option value={node.node_id}>
					{node.name || node.node_id} ({node.node_id}) · {node.state}
				</option>
			{/each}
		</select>
	</FormField>

	<FormField label="Name" required>
		<Input bind:value={name} placeholder="ubuntu-22.04" disabled={busy} />
	</FormField>

	<FormField label="qcow2 file" required helper="One qcow2 disk image, up to 100 GiB.">
		<input
			type="file"
			accept=".qcow2"
			onchange={handleFileChange}
			disabled={busy}
			class="w-full text-sm text-(--content-muted) file:mr-4 file:py-2 file:px-4 file:rounded-full file:border-0 file:text-sm file:font-semibold file:bg-accent/10 file:text-accent hover:file:bg-accent/20 cursor-pointer"
		/>
		{#if file}
			<span class="text-xs text-muted">Selected: {file.name} ({file.size} bytes)</span>
		{/if}
	</FormField>

	<FormField label="Expected SHA-256" helper="Optional; upload fails without publishing if it does not match.">
		<Input bind:value={checksum} placeholder="sha256:…" disabled={busy} />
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

	{#if busy}
		<div class="upload-progress" role="status" aria-live="polite">
			<progress max="100" value={progress.percent} class="w-full"></progress>
			<div class="flex justify-between text-xs text-muted">
				<span>Uploading {progress.percent}%</span>
				<button type="button" class="underline" onclick={cancelUpload}>Cancel upload</button>
			</div>
		</div>
	{/if}

	<div class="flex justify-end gap-2 pt-2">
		<button
			type="button"
			onclick={() => onCancel?.()}
			disabled={busy}
			class="button-secondary px-4 py-2 rounded-sm text-sm">Cancel</button
		>
		<button
			type="submit"
			disabled={busy || nodesLoading || eligibleNodes.length === 0}
			class="button-primary px-4 py-2 rounded-sm text-sm"
		>
			{busy ? 'Uploading…' : 'Upload image'}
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
	.upload-progress {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}
</style>
