import { inventory } from '#lib/stores/inventory.svelte.ts';
import { nodeStatusFromResource } from '#lib/webui/node-state.ts';

/** Reactive clock so topology host status ages even when inventory polling fails. */
let topologyNowMs = $state(Date.now());
let clockUsers = 0;
let clockTimer: ReturnType<typeof setInterval> | null = null;

export function startTopologyClock() {
	topologyNowMs = Date.now();
	clockUsers += 1;
	if (!clockTimer) {
		clockTimer = setInterval(() => {
			topologyNowMs = Date.now();
		}, 1000);
	}
	return () => {
		clockUsers = Math.max(0, clockUsers - 1);
		if (clockUsers === 0 && clockTimer) {
			clearInterval(clockTimer);
			clockTimer = null;
		}
	};
}

function getVmNodeId(vm: { node_id?: string }): string {
	return vm.node_id ?? 'unassigned';
}

export function getDisplayNodes() {
	const nodes = inventory.nodes;
	const columns = Math.max(1, Math.ceil(Math.sqrt(Math.max(nodes.length, 1))));
	return nodes.map((n, i) => {
		const hostVms = inventory.vms.filter((vm) => getVmNodeId(vm) === n.id);
		const status = nodeStatusFromResource(n, topologyNowMs);
		return {
			...n,
			x: 190 + (i % columns) * 260,
			y: 245 + Math.floor(i / columns) * 230,
			status:
				status === 'online'
					? 'healthy'
					: status === 'error'
						? 'danger'
						: status === 'maintenance'
							? 'warning'
							: status === 'offline'
								? 'warning'
								: 'unknown',
			vmCount: hostVms.length
		};
	});
}

export function getDisplayVms() {
	const displayNodes = getDisplayNodes();
	const siblingIndex = new Map<string, number>();
	const siblingCount = new Map<string, number>();
	for (const vm of inventory.vms) {
		const nodeId = getVmNodeId(vm);
		siblingCount.set(nodeId, (siblingCount.get(nodeId) ?? 0) + 1);
	}

	return inventory.vms.map((v) => {
		const nodeId = getVmNodeId(v);
		const parent = displayNodes.find((n) => n.id === nodeId);
		const index = siblingIndex.get(nodeId) ?? 0;
		siblingIndex.set(nodeId, index + 1);
		const total = siblingCount.get(nodeId) ?? 1;
		const spread = Math.min(320, Math.max(120, total * 82));
		const offset = total === 1 ? 0 : -spread / 2 + (spread / Math.max(total - 1, 1)) * index;
		const isRunning = v.actual_state === 'running';
		// #799: `unknown` means "not observed" — neither running nor
		// failed. Colour it neutral instead of warning, and label it
		// honestly. The console action stays disabled (status != healthy).
		const status = isRunning
			? 'healthy'
			: v.actual_state === 'failed' || v.actual_state === 'error'
				? 'danger'
				: v.actual_state === 'unknown' || !v.actual_state
					? 'unknown'
					: 'warning';
		return {
			...v,
			x: parent ? parent.x + offset : 120 + index * 100,
			y: parent ? parent.y - 110 : 95,
			status,
			nodeId,
			stateLabel: isRunning ? 'Running' : v.actual_state === 'unknown' || !v.actual_state ? 'Not observed' : v.actual_state
		};
	});
}

export function getTopologyBox() {
	const points = [...getDisplayNodes(), ...getDisplayVms()];
	if (points.length === 0) return { x: 0, y: 0, width: 800, height: 600 };
	const xs = points.map((p: any) => p.x);
	const ys = points.map((p: any) => p.y);
	const x = Math.min(...xs) - 170;
	const y = Math.min(...ys) - 120;
	const width = Math.max(800, Math.max(...xs) - x + 170);
	const height = Math.max(600, Math.max(...ys) - y + 140);
	return { x, y, width, height };
}

export function getShowMinimap() { return inventory.nodes.length + inventory.vms.length > 12; }

export function getStatusColor(status: string) {
	switch (status) {
		case 'healthy': return 'var(--color-success)';
		case 'warning': return 'var(--color-warning)';
		case 'danger': return 'var(--color-danger)';
		default: return 'var(--chv-color-neutral-400)';
	}
}
