<script lang="ts">
	/**
	 * Drag-source palette rail for the Architecture Designer canvas.
	 *
	 * Renders one button per `PaletteEntry`. Each button advertises its kind
	 * via the HTML5 drag data type `application/chv-palette-kind`; the canvas
	 * pane reads that value on drop and converts it into a new node via
	 * `architectureCanvasStore.addNode(kind, position, name)`.
	 *
	 * Lucide icons are picked at render time from a static dictionary so
	 * tree-shaking still works (no dynamic `lucide-svelte/icons/<name>`
	 * imports). Adding a new palette kind requires adding a row here AND in
	 * `palette.ts` — the agent A `palette.test.ts` enforces parity at compile
	 * time.
	 */
	import { PALETTE } from '#lib/components/architectures/canvas/palette.ts';
	import type { NodeKind } from '#lib/components/architectures/canvas/edge-rules.ts';
	import type { ComponentType, SvelteComponent } from 'svelte';
	import Tooltip from '#lib/components/shared/Tooltip.svelte';
	import { Server, Network, HardDrive, Disc, Layers, Box, User, Shield } from 'lucide-svelte';

	interface Props {
		onAdd: (kind: NodeKind) => void;
	}

	let { onAdd }: Props = $props();
	let announcement = $state('');
	let suppressClickUntil = 0;

	// `lucide-svelte` v1.0.x ships icons as legacy `SvelteComponentTyped`
	// classes; widen the dictionary type to `ComponentType` so TypeScript
	// accepts the assignment without losing the "must be a Svelte component"
	// guarantee.
	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	type IconComponent = ComponentType<SvelteComponent<any, any, any>>;

	const ICON_FOR_KIND: Record<NodeKind, IconComponent> = {
		host: Server,
		network: Network,
		datastore: HardDrive,
		image: Disc,
		template: Layers,
		instance: Box,
		user: User,
		role: Shield
	};

	export const PALETTE_DRAG_TYPE = 'application/chv-palette-kind';

	function onDragStart(event: DragEvent, kind: NodeKind): void {
		if (!event.dataTransfer) return;
		event.dataTransfer.setData(PALETTE_DRAG_TYPE, kind);
		event.dataTransfer.effectAllowed = 'copy';
	}

	function onDragEnd(): void {
		suppressClickUntil = Date.now() + 300;
	}

	function onPaletteClick(kind: NodeKind, label: string): void {
		if (Date.now() < suppressClickUntil) return;
		onAdd(kind);
		announcement = `${label} added to canvas and selected in the inspector.`;
	}
</script>

<aside class="palette" aria-label="Resource palette" data-testid="canvas-palette">
	<h3 class="palette-title">Add resource</h3>
	<ul class="palette-list">
		{#each PALETTE as entry (entry.kind)}
			{@const Icon = ICON_FOR_KIND[entry.kind]}
			<li>
			<Tooltip content={entry.description} pinOnClick={false}>
				{#snippet children(id)}<button
					type="button"
					class="palette-item"
					draggable="true"
					ondragstart={(e) => onDragStart(e, entry.kind)}
					ondragend={onDragEnd}
					onclick={() => onPaletteClick(entry.kind, entry.label)}
					aria-describedby={id}
					data-testid={`palette-tile-${entry.kind}`}
					data-palette-kind={entry.kind}
				>
					<span class="icon" aria-hidden="true"><Icon size={18} /></span>
					<span class="label">{entry.label}</span>
				</button>{/snippet}
			</Tooltip>
			</li>
		{/each}
	</ul>
	<p class="hint">Select a resource to add it at the canvas center, or drag it to choose a position.</p>
	<span class="sr-only" aria-live="polite">{announcement}</span>
</aside>

<style>
	.palette {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.55rem;
		width: 152px;
		background: var(--shell-surface-muted);
		border-right: 1px solid var(--shell-line);
		font-family: var(--chv-font-sans, 'IBM Plex Sans', system-ui, sans-serif);
	}
	.palette-title {
		margin: 0;
		font-size: var(--chv-text-xs, 0.6875rem);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--shell-text-secondary);
	}
	.palette-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
	}
	.palette-list > li :global(.tooltip-root) { display: flex; width: 100%; }
	.palette-item {
		display: flex;
		align-items: center;
		gap: 0.35rem;
		width: 100%;
		min-height: 2rem;
		padding: 0.25rem 0.35rem;
		text-align: left;
		font-size: var(--chv-text-sm, 0.8125rem);
		font-weight: 500;
		color: var(--shell-text);
		background: var(--shell-surface);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		cursor: grab;
	}
	.palette-item:hover {
		background: var(--shell-accent-soft);
		border-color: var(--shell-accent);
	}
	.palette-item:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 1px;
	}
	.palette-item:active {
		cursor: grabbing;
	}
	.label { min-width: 0; overflow-wrap: anywhere; }
	.icon {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 18px;
		height: 18px;
		color: var(--shell-accent);
	}
	.hint {
		margin: 0.25rem 0 0 0;
		font-size: var(--chv-text-xs, 0.6875rem);
		color: var(--shell-text-muted);
		line-height: 1.3;
	}
	@media (max-width: 720px) {
		.palette { width: 112px; padding: 0.35rem; }
		.palette-item { gap: 0.25rem; padding: 0.2rem; font-size: var(--chv-text-xs); }
		.icon { width: 16px; height: 16px; }
	}
	@media (pointer: coarse) {
		.palette-item { min-height: var(--control-height-comfortable, 2.5rem); }
	}
</style>
