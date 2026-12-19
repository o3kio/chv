<script lang="ts">
	import { onMount } from 'svelte';
	import { selection } from '#lib/stores/selection.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { getVm } from '#lib/bff/vms.ts';
	import { getNode } from '#lib/bff/nodes.ts';
	import { fade } from 'svelte/transition';
	import { ChevronRight, Loader2 } from 'lucide-svelte';
	import InspectorHeader from './InspectorHeader.svelte';
	import EntityIdentity from './EntityIdentity.svelte';
	import PostureCard from './PostureCard.svelte';
	import PropertyMesh from './PropertyMesh.svelte';
	import MutationControls from './MutationControls.svelte';
	import InspectorEmptyState from './InspectorEmptyState.svelte';
	import {
		nodeObservationFromPlacement,
		nodeStatusFromResource,
		normalizeNodeStatus
	} from '#lib/webui/node-state.ts';

	interface Props {
		onClose?: () => void;
	}

	let { onClose }: Props = $props();

	const active = $derived(selection.active);
	let details = $state<any>(null);
	let isLoading = $state(false);
	let nowMs = $state(Date.now());
	let detailRequestSeq = 0;

	onMount(() => {
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	const liveNode = $derived(
		active.type === 'node' && active.id
			? (liveState.nodes.find((node) => node.id === active.id) ?? null)
			: null
	);

	// Node status is recomputed from raw evidence + receipt time on every tick
	// and from live inventory updates, rather than frozen at fetch time.
	const displayedStatus = $derived.by(() => {
		if (!details) return '';
		if (active.type !== 'node') return details.status;
		const detailReceivedAt = details.metadata_received_at_ms ?? null;
		if (liveNode) {
			const liveReceivedAt = liveNode.metadata_received_at_ms ?? null;
			if (
				detailReceivedAt === null ||
				(liveReceivedAt !== null && liveReceivedAt >= detailReceivedAt)
			) {
				return nodeStatusFromResource(liveNode, nowMs);
			}
		}
		return normalizeNodeStatus(
			details.state,
			details.health,
			details.placement,
			details.maintenance,
			nowMs,
			detailReceivedAt
		);
	});

	const displayedObservation = $derived.by(() => {
		if (!details || active.type !== 'node') return null;
		const detailReceivedAt = details.metadata_received_at_ms ?? null;
		if (liveNode) {
			const liveReceivedAt = liveNode.metadata_received_at_ms ?? null;
			if (
				detailReceivedAt === null ||
				(liveReceivedAt !== null && liveReceivedAt >= detailReceivedAt)
			) {
				const placement =
					liveNode.placement ??
					(liveNode.observation_age_seconds !== undefined ||
					liveNode.inventory_age_seconds !== undefined
						? {
								evidence_age_seconds: liveNode.observation_age_seconds ?? null,
								inventory_age_seconds: liveNode.inventory_age_seconds ?? null
							}
						: null);
				return nodeObservationFromPlacement(placement, nowMs, liveReceivedAt);
			}
		}
		const placement =
			details.placement ??
			(details.observation_age_seconds !== undefined ||
			details.inventory_age_seconds !== undefined
				? {
						evidence_age_seconds: details.observation_age_seconds ?? null,
						inventory_age_seconds: details.inventory_age_seconds ?? null
					}
				: null);
		return nodeObservationFromPlacement(placement, nowMs, detailReceivedAt);
	});

	$effect(() => {
		const type = active.type;
		const id = active.id;
		const requestId = ++detailRequestSeq;
		details = null;
		if (!id) {
			isLoading = false;
			return;
		}
		isLoading = true;
		void fetchDetails(type, id, requestId);
		return () => {
			// Invalidate this request when the selection changes or the drawer
			// unmounts so late responses/finally blocks cannot mutate new state.
			if (detailRequestSeq === requestId) detailRequestSeq += 1;
		};
	});

	function normalizeVmState(state: string): string {
		return state.toLowerCase();
	}

	async function fetchDetails(type: string, id: string, requestId: number) {
		// Browser sessions use HttpOnly cookies; getStoredToken() is always
		// null there, so never gate detail loads on a bearer token.
		try {
			let nextDetails: any = null;
			if (type === 'node') {
				const res = await getNode({ node_id: id });
				if (requestId !== detailRequestSeq) return;
				const summary = res.summary;
				const receivedAtMs = Date.now();
				nextDetails = {
					...summary,
					id: summary.node_id,
					metadata_received_at_ms: receivedAtMs,
					version: summary.version
				};
			} else if (type === 'vm') {
				const res = await getVm({ vm_id: id });
				if (requestId !== detailRequestSeq) return;
				const summary = res.summary;
				// #799: never present the CP desired projection as an
				// observation. `observed_power_state` is null when the agent
				// has not observed the VM, so surface it as `unknown`.
				const observed = summary.observed_power_state
					? normalizeVmState(summary.observed_power_state)
					: 'unknown';
				nextDetails = {
					...summary,
					id: summary.vm_id,
					actual_state: observed,
					status: observed
				};
			}
			if (requestId !== detailRequestSeq) return;
			details = nextDetails;
		} catch (err) {
			if (requestId !== detailRequestSeq) return;
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.error('Failed to fetch inspector details:', err);
			details = null;
		} finally {
			if (requestId === detailRequestSeq) isLoading = false;
		}
	}
</script>

<div class="flex flex-col h-full bg-(--bg-surface)">
	<InspectorHeader {onClose} />

	{#if active.id}
		<div class="flex-1 p-5 flex flex-col gap-6 overflow-y-auto" in:fade={{ duration: 100 }}>
			<EntityIdentity type={active.type} label={active.label ?? ''} id={active.id ?? ''} />

			{#if isLoading}
				<div class="py-12 flex flex-col items-center gap-3 text-[10px] font-extrabold text-(--chv-color-neutral-500)">
					<Loader2 size={16} class="animate-spin" />
					<span>Loading details…</span>
				</div>
			{:else if details}
				<div class="flex flex-col gap-6">
					<div class="flex flex-col gap-2.5">
						<div class="text-[9px] font-extrabold text-(--chv-color-neutral-500) uppercase tracking-widest">Status</div>
						<PostureCard
							status={displayedStatus}
							actual_state={details.actual_state}
							observation={displayedObservation}
						/>
					</div>

					{#if details.version}
						<div class="flex flex-col gap-2.5">
							<div class="text-[9px] font-extrabold text-(--chv-color-neutral-500) uppercase tracking-widest">Properties</div>
							<PropertyMesh version={details.version} />
						</div>
					{/if}

					<div class="flex flex-col gap-2.5">
						<div class="text-[9px] font-extrabold text-(--chv-color-neutral-500) uppercase tracking-widest">Actions</div>
						<MutationControls />
					</div>

					<a href={`/${active.type}s/${active.id}`} class="flex items-center justify-between p-3 bg-[rgba(var(--color-primary-rgb),0.1)] text-primary no-underline text-[10px] font-extrabold rounded-xs mt-2 hover:bg-[rgba(var(--color-primary-rgb),0.15)]">
						<span>Open full details</span>
						<ChevronRight size={14} />
					</a>
				</div>
			{/if}
		</div>
	{:else}
		<InspectorEmptyState />
	{/if}
</div>
