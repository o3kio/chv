<script lang="ts">
	import { selection } from '#lib/stores/selection.svelte.ts';
	import { getStoredToken } from '#lib/api/client.ts';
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

	interface Props {
		onClose?: () => void;
	}

	let { onClose }: Props = $props();

	const active = $derived(selection.active);
	let details = $state<any>(null);
	let isLoading = $state(false);

	$effect(() => {
		if (active.id) {
			fetchDetails(active.type, active.id);
		} else {
			details = null;
		}
	});

	function normalizeNodeStatus(state: string): string {
		const s = state.trim().toLowerCase();
		if (s.includes('error') || s.includes('fail')) return 'error';
		if (s.includes('maint')) return 'maintenance';
		if (s.includes('ready') || s.includes('online') || s.includes('active')) return 'online';
		if (s.includes('offline') || s.includes('unreachable') || s.includes('degraded')) return 'offline';
		return 'unknown';
	}

	function normalizeVmState(state: string): string {
		return state.toLowerCase();
	}

	async function fetchDetails(type: string, id: string) {
		const token = getStoredToken();
		if (!token) return;

		isLoading = true;

		try {
			if (type === 'node') {
				const res = await getNode({ node_id: id }, token);
				const summary = res.summary;
				details = {
					...summary,
					id: summary.node_id,
					status: normalizeNodeStatus(summary.state),
					version: summary.version
				};
			} else if (type === 'vm') {
				const res = await getVm({ vm_id: id }, token);
				const summary = res.summary;
				// #799: never present the CP desired projection as an
				// observation. `observed_power_state` is null when the agent
				// has not observed the VM, so surface it as `unknown`.
				const observed = summary.observed_power_state
					? normalizeVmState(summary.observed_power_state)
					: 'unknown';
				details = {
					...summary,
					id: summary.vm_id,
					actual_state: observed,
					status: observed
				};
			}
		} catch (err) {
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.error('Failed to fetch inspector details:', err);
			details = null;
		} finally {
			isLoading = false;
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
						<PostureCard status={details.status} actual_state={details.actual_state} />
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
