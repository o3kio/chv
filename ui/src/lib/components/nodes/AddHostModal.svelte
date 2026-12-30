<script lang="ts">
	import { onDestroy } from 'svelte';
	import { beforeNavigate } from '$app/navigation';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import AddHostIdentityStep from './AddHostIdentityStep.svelte';
	import JoinBundlePanel from './JoinBundlePanel.svelte';
	import AddHostStatusPanel from './AddHostStatusPanel.svelte';
	import CancelInvitationDialog from './CancelInvitationDialog.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { getEnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
	import type {
		CreateEnrollmentInvitationResponse,
		EnrollmentInvitation,
		JoinBundle,
		NodeEnrollmentCapability
	} from '#lib/bff/node-enrollment.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { registerSessionResetListener } from '#lib/stores/session-reset.ts';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import {
		bundleInstallCommand,
		enrollmentErrorMessage,
		isTerminalInvitationStatus
	} from '#lib/webui/node-enrollment.ts';

	type Stage = 'identity' | 'bundle' | 'waiting' | 'consumed' | 'ended';

	interface Props {
		open?: boolean;
		capabilities?: NodeEnrollmentCapability | null;
		onClose?: () => void;
	}

	let { open = $bindable(false), capabilities = null, onClose }: Props = $props();

	type Draft = { nodeId: string; displayName: string; advertiseAddr: string };

	let stage = $state<Stage>('identity');
	let draft = $state<Draft | null>(null);
	let submitting = $state(false);
	let invitation = $state<EnrollmentInvitation | null>(null);
	let joinBundle = $state<JoinBundle | null>(null);
	let bundleFilename = $state('');
	let nowMs = $state(Date.now());
	let copiedCommand = $state(false);
	let pollingError = $state('');
	let cancelOpen = $state(false);
	let pollToken = 0;
	let pollTimer: ReturnType<typeof setTimeout> | null = null;
	let copyTimer: ReturnType<typeof setTimeout> | null = null;
	let pollErrors = 0;

	$effect(() => {
		if (!open) return;
		nowMs = Date.now();
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	$effect(() => {
		if (!open) resetAll();
	});

	beforeNavigate(() => {
		if (!open) return;
		resetAll();
		open = false;
	});

	const unregisterSessionReset = registerSessionResetListener(() => {
		if (!open) return;
		resetAll();
		open = false;
	});

	onDestroy(() => {
		unregisterSessionReset();
		resetAll();
		if (copyTimer) clearTimeout(copyTimer);
	});

	function stopPolling() {
		pollToken += 1;
		if (pollTimer) {
			clearTimeout(pollTimer);
			pollTimer = null;
		}
	}

	function clearSensitive() {
		joinBundle = null;
		bundleFilename = '';
		copiedCommand = false;
		if (copyTimer) {
			clearTimeout(copyTimer);
			copyTimer = null;
		}
	}

	function resetAll() {
		stopPolling();
		clearSensitive();
		invitation = null;
		pollingError = '';
		pollErrors = 0;
		cancelOpen = false;
		draft = null;
		stage = 'identity';
	}

	function closeModal() {
		if (submitting) return;
		open = false;
		resetAll();
		onClose?.();
	}

	function handleModalClose() {
		resetAll();
		onClose?.();
	}

	function handleCreated(result: CreateEnrollmentInvitationResponse) {
		invitation = result.invitation;
		joinBundle = result.join_bundle;
		bundleFilename = result.bundle_filename;
		nowMs = Date.now();
		pollingError = '';
		pollErrors = 0;
		stage = 'bundle';
		startPolling();
	}

	function schedulePoll(token: number, delayMs: number) {
		if (pollTimer) clearTimeout(pollTimer);
		pollTimer = setTimeout(() => {
			pollTimer = null;
			void pollOnce(token);
		}, delayMs);
	}

	function startPolling() {
		stopPolling();
		const token = pollToken;
		schedulePoll(token, 3000);
	}

	function applyPolledInvitation(next: EnrollmentInvitation) {
		invitation = next;
		if (next.status === 'consumed') {
			stage = 'consumed';
			stopPolling();
			clearSensitive();
			void liveState
				.invalidateAndRefresh({ patterns: ['nodes:', 'node-enrollment:'] })
				.catch(() => undefined);
		} else if (isTerminalInvitationStatus(next.status)) {
			stage = 'ended';
			stopPolling();
			clearSensitive();
		}
	}

	async function pollOnce(token: number) {
		const id = invitation?.invitation_id;
		if (!id || token !== pollToken || !open) return;
		try {
			const res = await getEnrollmentInvitation(id, getStoredToken() ?? undefined);
			if (token !== pollToken || !open) return;
			pollingError = '';
			pollErrors = 0;
			applyPolledInvitation(res.invitation);
			if (!isTerminalInvitationStatus(invitation?.status ?? 'expired')) {
				schedulePoll(token, 3000);
			}
		} catch (err) {
			if (token !== pollToken || !open) return;
			pollingError = enrollmentErrorMessage(err, 'status refresh failed');
			pollErrors += 1;
			schedulePoll(token, Math.min(30000, 3000 * 2 ** Math.min(pollErrors, 4)));
		}
	}

	function continueToWaiting() {
		clearSensitive();
		stage = 'waiting';
	}

	function downloadBundle() {
		if (!joinBundle) return;
		const name = bundleFilename || `chv-join-${joinBundle.node_id}.chvjoin`;
		const blob = new Blob([`${JSON.stringify(joinBundle, null, 2)}\n`], {
			type: 'application/json'
		});
		const url = URL.createObjectURL(blob);
		try {
			const anchor = document.createElement('a');
			anchor.href = url;
			anchor.download = name;
			document.body.appendChild(anchor);
			anchor.click();
			anchor.remove();
		} finally {
			URL.revokeObjectURL(url);
		}
	}

	async function copyCommand() {
		if (!bundleFilename) return;
		try {
			await navigator.clipboard.writeText(bundleInstallCommand(bundleFilename));
			copiedCommand = true;
			if (copyTimer) clearTimeout(copyTimer);
			copyTimer = setTimeout(() => {
				copiedCommand = false;
			}, 2000);
		} catch {
			toast.error('Clipboard unavailable — copy the command manually');
		}
	}

	function handleCancelled(cancelled: EnrollmentInvitation) {
		invitation = cancelled;
		stage = 'ended';
		stopPolling();
		clearSensitive();
	}

	function reissue() {
		if (!invitation) return;
		draft = {
			nodeId: invitation.node_id,
			displayName: invitation.display_name ?? '',
			advertiseAddr: invitation.expected_advertise_addr
		};
		pollingError = '';
		stopPolling();
		clearSensitive();
		invitation = null;
		stage = 'identity';
	}
</script>

<Modal
	bind:open
	title="Add host"
	description="Enroll a fresh compute node without restarting or reconfiguring the cluster."
	width="wide"
	closeDisabled={submitting}
	onClose={handleModalClose}
>
	{#if stage === 'identity'}
		<AddHostIdentityStep {capabilities} initial={draft} onCancel={closeModal} onCreated={handleCreated} />
	{:else if stage === 'bundle' && invitation && joinBundle}
		<JoinBundlePanel
			{invitation}
			bundle={joinBundle}
			filename={bundleFilename}
			{nowMs}
			copied={copiedCommand}
			onDownload={downloadBundle}
			onCopyCommand={() => void copyCommand()}
			onContinue={continueToWaiting}
		/>
	{:else if invitation}
		<AddHostStatusPanel
			{invitation}
			stage={stage === 'consumed' ? 'consumed' : stage === 'ended' ? 'ended' : 'waiting'}
			{nowMs}
			{pollingError}
			onCancel={() => (cancelOpen = true)}
			onReissue={reissue}
			onClose={closeModal}
		/>
	{/if}
</Modal>

{#if invitation}
	<CancelInvitationDialog
		bind:open={cancelOpen}
		invitationId={invitation.invitation_id}
		nodeId={invitation.node_id}
		onCancelled={handleCancelled}
	/>
{/if}
