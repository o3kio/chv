<script lang="ts">
	import { untrack } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { createEnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
	import type {
		CreateEnrollmentInvitationResponse,
		NodeEnrollmentCapability
	} from '#lib/bff/node-enrollment.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import {
		enrollmentErrorMessage,
		normalizeUnicastIp,
		validateDisplayName,
		validateNodeId
	} from '#lib/webui/node-enrollment.ts';

	interface Draft {
		nodeId?: string;
		displayName?: string;
		advertiseAddr?: string;
	}

	interface Props {
		capabilities?: NodeEnrollmentCapability | null;
		initial?: Draft | null;
		onCancel: () => void;
		onCreated: (result: CreateEnrollmentInvitationResponse) => void;
	}

	let { capabilities = null, initial = null, onCancel, onCreated }: Props = $props();

	let nodeId = $state(untrack(() => initial?.nodeId ?? ''));
	let displayName = $state(untrack(() => initial?.displayName ?? ''));
	let advertiseAddr = $state(untrack(() => initial?.advertiseAddr ?? ''));
	let fieldErrors = $state<{ nodeId?: string; displayName?: string; advertiseAddr?: string }>({});
	let formError = $state('');
	let submitting = $state(false);

	const ttlMinutes = $derived(
		Math.round((capabilities?.invitation_ttl_default_seconds ?? 1800) / 60)
	);

	async function handleCreate(event?: SubmitEvent) {
		event?.preventDefault();
		if (submitting) return;
		formError = '';
		const nodeIdError = validateNodeId(nodeId);
		const displayNameError = validateDisplayName(displayName);
		const ip = normalizeUnicastIp(advertiseAddr);
		fieldErrors = {
			...(nodeIdError ? { nodeId: nodeIdError } : {}),
			...(displayNameError ? { displayName: displayNameError } : {}),
			...(ip.error ? { advertiseAddr: ip.error } : {})
		};
		if (nodeIdError || displayNameError || ip.error || !ip.value) return;

		submitting = true;
		try {
			const trimmedNodeId = nodeId.trim();
			const trimmedName = displayName.trim();
			const result = await mutateWithRefresh(
				() =>
					createEnrollmentInvitation(
						{
							node_id: trimmedNodeId,
							display_name: trimmedName || null,
							expected_advertise_addr: ip.value!
						},
						getStoredToken() ?? undefined
					),
				{
					patterns: ['nodes:', 'node-enrollment:'],
					skipOperationNormalization: true,
					successMessage: 'Host enrollment invitation created',
					errorMessage: 'Failed to create enrollment invitation',
					operation: {
						action: 'node_enrollment_invitation_create',
						actionLabel: 'Create host enrollment invitation',
						targetKind: 'node_enrollment_invitation',
						targetId: trimmedNodeId,
						targetLabel: trimmedName || trimmedNodeId
					}
				}
			);
			onCreated(result);
		} catch (err) {
			formError = enrollmentErrorMessage(err, 'Failed to create enrollment invitation');
		} finally {
			submitting = false;
		}
	}
</script>

<form id="add-host-form" onsubmit={handleCreate} class="flex flex-col gap-4">
	{#if formError}
		<div class="rounded-xs border border-danger/40 bg-danger/5 px-3 py-2 text-xs text-danger" role="alert">
			{formError}
		</div>
	{/if}
	<p class="m-0 text-xs text-(--shell-text-muted)">
		This creates an enrollment-only one-time bundle. Existing services are not restarted. The
		invitation expires in {ttlMinutes} minutes.
	</p>
	<FormField
		label="Node ID"
		required
		labelFor="add-host-node-id"
		error={fieldErrors.nodeId}
		helper="Letters, digits, dots, underscores, or hyphens (max 253). This is the TLS identity and cannot be changed."
	>
		<input
			id="add-host-node-id"
			class="w-full rounded-xs border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm text-(--content-text)"
			bind:value={nodeId}
			disabled={submitting}
			autocomplete="off"
			spellcheck="false"
			placeholder="e.g. hv-01"
		/>
	</FormField>
	<FormField
		label="Management IP"
		required
		labelFor="add-host-advertise-addr"
		error={fieldErrors.advertiseAddr}
		helper="Required canonical unicast IPv4 or IPv6 address the control plane dials. No silent auto-detection."
	>
		<input
			id="add-host-advertise-addr"
			class="w-full rounded-xs border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm text-(--content-text)"
			bind:value={advertiseAddr}
			disabled={submitting}
			autocomplete="off"
			spellcheck="false"
			placeholder="e.g. 192.0.2.11"
		/>
	</FormField>
	<FormField
		label="Display name (optional)"
		labelFor="add-host-display-name"
		error={fieldErrors.displayName}
		helper="Shown in the Hosts list; max 128 bytes."
	>
		<input
			id="add-host-display-name"
			class="w-full rounded-xs border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm text-(--content-text)"
			bind:value={displayName}
			disabled={submitting}
			autocomplete="off"
		/>
	</FormField>
	<div class="flex flex-wrap justify-end gap-2">
		<Button variant="secondary" onclick={onCancel} disabled={submitting}>Cancel</Button>
		<Button variant="primary" type="submit" loading={submitting}>Issue invitation</Button>
	</div>
</form>
