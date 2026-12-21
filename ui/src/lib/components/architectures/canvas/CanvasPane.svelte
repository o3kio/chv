<script lang="ts">
	/**
	 * Inner pane for the Architecture Designer canvas.
	 *
	 * Hosts `<SvelteFlow>` itself plus the drop / connect / delete / click
	 * handlers. Lives as a separate file so that `useSvelteFlow()` is invoked
	 * inside a `<SvelteFlowProvider>` tree (the parent `Canvas.svelte` wraps
	 * the provider). Splitting also keeps each file under the 300-line
	 * component cap enforced by `component-size.test.ts`.
	 */
	import {
		SvelteFlow,
		Background,
		Controls,
		ConnectionMode,
		useSvelteFlow,
		type NodeTypes,
		type Connection,
		type Node as FlowNode,
		type Edge as FlowEdge
	} from '@xyflow/svelte';
	import { untrack } from 'svelte';

	import { architectureCanvasStore } from '#lib/stores/architecture-canvas-store.svelte.ts';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import type { NodeKind } from './edge-rules.ts';
	import { nextDefaultName, readDraggedKind } from './canvas-handlers';

	interface Props {
		/** Decorated nodes (with `findingSeverity` injected by Canvas.svelte). */
		nodes: ReadonlyArray<FlowNode>;
		/** Mapping of NodeKind → per-kind Svelte Flow node component. */
		nodeTypes: NodeTypes;
		/** Accessible palette-add request, positioned relative to the visible canvas. */
		addRequest: { kind: NodeKind; id: number } | null;
	}

	let { nodes, nodeTypes, addRequest }: Props = $props();
	let paneElement = $state<HTMLDivElement | null>(null);
	let lastAddRequestId = 0;

	const { screenToFlowPosition } = useSvelteFlow();

	// Svelte Flow needs concrete `nodes` / `edges` array bindings for its
	// internal store sync. We mirror the upstream reactive arrays into local
	// `$state` arrays via `$effect` (so drag-position changes from SvelteFlow
	// flow back through `bind:`) and seed both arrays empty so that the
	// initial `[...nodes]` capture warning doesn't fire.
	let flowNodes = $state<FlowNode[]>([]);
	let flowEdges = $state<FlowEdge[]>([]);

	$effect(() => {
		flowNodes = [...nodes];
	});
	$effect(() => {
		flowEdges = [...architectureCanvasStore.edges];
	});
	$effect(() => {
		const request = addRequest;
		if (!request || request.id === lastAddRequestId) return;
		lastAddRequestId = request.id;
		untrack(() => {
			if (!paneElement) return;
			const rect = paneElement.getBoundingClientRect();
			const center = screenToFlowPosition({
				x: rect.left + rect.width / 2,
				y: rect.top + rect.height / 2
			});
			const position = { x: center.x - 78, y: center.y - 32 };
			while (architectureCanvasStore.nodes.some((node) =>
				Math.abs(node.position.x - position.x) < 165 && Math.abs(node.position.y - position.y) < 72
			)) {
				position.x += 190;
			}
			const name = nextDefaultName(request.kind, architectureCanvasStore.nodes);
			architectureCanvasStore.addNode(request.kind, position, name);
			architectureCanvasStore.selectedNodeId = architectureCanvasStore.nodes.find(
				(node) => node.data.kind === request.kind && node.data.name === name
			)?.id ?? null;
		});
	});

	function onConnect(connection: Connection): void {
		const result = architectureCanvasStore.addEdgeInferred(connection.source, connection.target);
		if (!result.ok) {
			toast.error(result.reason);
		}
	}

	function onDelete(params: { nodes: FlowNode[]; edges: FlowEdge[] }): void {
		for (const e of params.edges) {
			architectureCanvasStore.removeEdge(e.id);
		}
		for (const n of params.nodes) {
			architectureCanvasStore.removeNode(n.id);
		}
	}

	function onNodeClick({ node }: { node: FlowNode }): void {
		architectureCanvasStore.selectedNodeId = node.id;
	}

	function onPaneClick(): void {
		architectureCanvasStore.selectedNodeId = null;
	}

	function onDragOver(event: DragEvent): void {
		event.preventDefault();
		if (event.dataTransfer) {
			event.dataTransfer.dropEffect = 'copy';
		}
	}

	function onDrop(event: DragEvent): void {
		event.preventDefault();
		const kind = readDraggedKind(event);
		if (kind === null) return;
		const position = screenToFlowPosition({ x: event.clientX, y: event.clientY });
		const name = nextDefaultName(kind, architectureCanvasStore.nodes);
		architectureCanvasStore.addNode(kind, position, name);
		architectureCanvasStore.selectedNodeId = architectureCanvasStore.nodes.find(
			(node) => node.data.kind === kind && node.data.name === name
		)?.id ?? null;
	}
</script>

<div
	bind:this={paneElement}
	class="pane"
	role="application"
	aria-label="Architecture canvas"
	data-testid="canvas-dropzone"
	ondragover={onDragOver}
	ondrop={onDrop}
>
	<SvelteFlow
		bind:nodes={flowNodes}
		bind:edges={flowEdges}
		{nodeTypes}
		onconnect={onConnect}
		ondelete={onDelete}
		onnodeclick={onNodeClick}
		onpaneclick={onPaneClick}
		connectionMode={ConnectionMode.Loose}
		fitView
		deleteKey={['Backspace', 'Delete']}
	>
		<Background />
		<Controls />
	</SvelteFlow>
</div>

<style>
	.pane {
		width: 100%;
		height: 100%;
		min-height: 520px;
		position: relative;
	}
	:global(.svelte-flow__controls) { border: 1px solid var(--shell-line); border-radius: var(--radius-xs); box-shadow: var(--chv-shadow-sm); overflow: hidden; }
	:global(.svelte-flow__controls-button) { width: 1.75rem; height: 1.75rem; background: var(--shell-surface); border-color: var(--shell-line); fill: var(--shell-text-secondary); }
	:global(.svelte-flow__controls-button:hover) { background: var(--content-hover); }
	@media (pointer: coarse) {
		:global(.svelte-flow__controls-button) {
			width: var(--control-height-comfortable, 2.5rem);
			height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
