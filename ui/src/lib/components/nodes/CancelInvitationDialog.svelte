<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { cancelEnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
	import type { EnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import {
		enrollmentErrorMessage,
		validateCancelReason
	} from '#lib/webui/node-enrollment.ts';

	interface Props {
		open?: boolean;
		invitationId: string;
		nodeId: string;
		onCancelled?: (invitation: EnrollmentInvitation) => void;
	}

	let { open = $bindable(false), invitationId, nodeId, onCancelled }: Props = $props();

	let reason = $state('');
	let error = $state('');
	let submitting = $state(false);

	function reset() {
		reason = '';
		error = '';
	}

	async function handleSubmit(event?: SubmitEvent) {
		event?.preventDefault();
		if (submitting) return;
		error = '';
		const reasonError = validateCancelReason(reason);
		if (reasonError) {
			error = reasonError;
			return;
		}
		submitting = true;
		try {
			const result = await mutateWithRefresh(
				() =>
					cancelEnrollmentInvitation(
						{
							invitation_id: invitationId,
							reason: reason.trim() || null
						},
						getStoredToken() ?? undefined
					),
				{
					patterns: ['nodes:', 'node-enrollment:'],
					skipOperationNormalization: true,
					errorMessage: 'Failed to cancel enrollment invitation',
					successMessage: 'Enrollment invitation cancelled',
					operation: {
						action: 'node_enrollment_invitation_cancel',
						actionLabel: 'Cancel host enrollment invitation',
						targetKind: 'node_enrollment_invitation',
						targetId: invitationId,
						targetLabel: nodeId
					}
				}
			);
			open = false;
			onCancelled?.(result.invitation);
			reset();
		} catch (err) {
			error = enrollmentErrorMessage(err, 'Failed to cancel enrollment invitation');
		} finally {
			submitting = false;
		}
	}

	$effect(() => {
		if (!open) reset();
	});
</script>

<Modal
	bind:open
	title="Cancel enrollment invitation"
	description={`Cancel the pending invitation for ${nodeId}? Its one-time bundle and token will stop working immediately.`}
	closeDisabled={submitting}
	onClose={reset}
>
	<form id="cancel-enrollment-invitation-form" onsubmit={handleSubmit} class="flex flex-col gap-3">
		{#if error}
			<div class="rounded-xs border border-danger/40 bg-danger/5 px-3 py-2 text-xs text-danger" role="alert">
				{error}
			</div>
		{/if}
		<FormField label="Reason (optional)" labelFor="cancel-enrollment-reason">
			<textarea
				id="cancel-enrollment-reason"
				class="min-h-20 w-full rounded-xs border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm text-(--content-text)"
				maxlength="512"
				placeholder="e.g. issued to the wrong host"
				bind:value={reason}
				disabled={submitting}
			></textarea>
		</FormField>
	</form>
	{#snippet footer()}
		<Button variant="secondary" onclick={() => (open = false)} disabled={submitting}>
			Keep invitation
		</Button>
		<Button
			variant="danger"
			type="submit"
			form="cancel-enrollment-invitation-form"
			loading={submitting}
		>
			Cancel invitation
		</Button>
	{/snippet}
</Modal>
