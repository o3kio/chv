<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import { ChevronRight, Info, ChevronLeft } from 'lucide-svelte';
	import { valueOrNotAvailable } from '#lib/webui/detail-presentation.ts';

	interface ConfigProp {
		label: string;
		value: string;
		subtext?: string;
		href?: string;
		copyLabel?: string;
		copyValue?: string;
	}

	interface Props {
		nodeId: string;
		configProps: ConfigProp[];
		open: boolean;
		onToggle: () => void;
	}

	let { nodeId, configProps, open, onToggle }: Props = $props();

	const host = $derived(valueOrNotAvailable(nodeId, 'Host placement was not supplied for this instance.'));
	const placementProps = $derived([
		{
			label: 'Host',
			value: host.value,
			...(nodeId
				? { href: `/nodes/${nodeId}`, copyLabel: 'Host ID', copyValue: nodeId }
				: { subtext: host.subtext })
		}
	]);

	const detailProps = $derived(
		configProps.map((prop) => {
			if (prop.label === 'Instance ID') {
				return { ...prop, ...(prop.value !== 'Not available' ? { copyLabel: 'Instance ID' } : {}) };
			}
			if (prop.label === 'Host ID') {
				return {
					...prop,
					...(nodeId
						? { href: `/nodes/${nodeId}`, copyLabel: 'Host ID' }
						: {})
				};
			}
			return { ...prop };
		})
	);
</script>

<aside class="support-area" class:support-area--collapsed={!open} aria-label="Instance details and placement">
	<div class="support-rail-control">
		<button
			class="support-toggle"
			type="button"
			onclick={onToggle}
			title={open ? 'Minimize details' : 'Expand details'}
			aria-label={open ? 'Minimize details' : 'Expand details'}
			aria-expanded={open}
			aria-controls="vm-support-rail-content"
		>
			{#if open}
				<ChevronRight size={14} aria-hidden="true" />
			{:else}
				<ChevronLeft size={14} aria-hidden="true" />
			{/if}
		</button>

		{#if !open}
			<button class="support-rail-tab" type="button" onclick={onToggle} title="Placement" aria-label="Expand placement details">
				<ChevronRight size={13} aria-hidden="true" />
			</button>
			<button class="support-rail-tab" type="button" onclick={onToggle} title="Instance details" aria-label="Expand instance details">
				<Info size={13} aria-hidden="true" />
			</button>
		{/if}
	</div>

	<div id="vm-support-rail-content" class="support-content" hidden={!open}>
		<SectionCard title="Placement" icon={ChevronRight}>
			<PropertyGrid columns={1} properties={placementProps} />
		</SectionCard>

		<SectionCard title="Instance details" icon={Info}>
			<PropertyGrid properties={detailProps} columns={1} />
		</SectionCard>
	</div>
</aside>

<style>
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
		position: sticky;
		top: 0.75rem;
	}

	.support-area--collapsed {
		align-items: stretch;
		gap: 0.35rem;
	}

	.support-content {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	.support-content[hidden] {
		display: none;
	}

	.support-rail-control {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}

	.support-toggle,
	.support-rail-tab {
		display: grid;
		place-items: center;
		width: 2.2rem;
		height: 2.2rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		color: var(--shell-text-muted);
		cursor: pointer;
	}

	.support-toggle:hover,
	.support-rail-tab:hover {
		border-color: var(--shell-accent);
		background: var(--shell-accent-soft);
		color: var(--shell-text);
	}

	@media (max-width: 1200px) {
		.support-area {
			position: static;
			align-items: flex-start;
		}

		.support-rail-control {
			flex-direction: row;
		}

		.support-content {
			width: 100%;
		}
	}

	@media (pointer: coarse) {
		.support-toggle,
		.support-rail-tab {
			width: var(--control-height-comfortable);
			height: var(--control-height-comfortable);
		}
	}
</style>
