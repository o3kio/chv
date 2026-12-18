/**
 * Pure model for the Infrastructure navigation tree (#1120).
 *
 * Hosts and instances are matched as one tree: a matching instance keeps its
 * (possibly differently named) host ancestor, while a matching host exposes
 * its children. Keys are derived from stable resource IDs, never names or
 * array positions, so refreshes do not move or remount rows.
 */

export const UNASSIGNED_BRANCH_KEY = 'branch-unassigned';

export interface NavTreeHost {
	id: string;
	name: string;
	status?: string;
}

export interface NavTreeVm {
	id: string;
	name: string;
	nodeId?: string | null;
}

export interface NavTreeHostBranch<TNode extends NavTreeHost, TVm extends NavTreeVm> {
	host: TNode;
	vms: TVm[];
}

export interface NavTreeUnassignedBranch<TVm extends NavTreeVm> {
	key: typeof UNASSIGNED_BRANCH_KEY;
	vms: TVm[];
}

export interface NavInfrastructureTree<TNode extends NavTreeHost, TVm extends NavTreeVm> {
	hosts: NavTreeHostBranch<TNode, TVm>[];
	unassigned: NavTreeUnassignedBranch<TVm> | null;
	normalizedQuery: string;
	isSearching: boolean;
	totalHostCount: number;
	totalVmCount: number;
	visibleVmCount: number;
	hasMatches: boolean;
	hasInventory: boolean;
}

export interface BuildNavTreeInput<TNode extends NavTreeHost, TVm extends NavTreeVm> {
	hosts: TNode[];
	vms: TVm[];
	query: string;
}

export function getHostExpansionKey(nodeId: string): string {
	return `host-${nodeId}`;
}

export function getUnassignedExpansionKey(): string {
	return UNASSIGNED_BRANCH_KEY;
}

function nameMatches(name: string, needle: string): boolean {
	return name.toLowerCase().includes(needle);
}

/**
 * Build the filtered navigation tree.
 *
 * Placement: a VM belongs to a host only when its `nodeId` matches a real
 * host ID. Missing, empty, or unknown node IDs remain in the Unassigned /
 * placement-pending branch; that branch is omitted when it has no VMs.
 *
 * Search: names are matched case-insensitively after trimming the query.
 * - Matching host: branch is retained with all of its children.
 * - Matching instance: branch is retained with only the matching children
 *   and the original host name.
 * - Unrelated branches are removed.
 */
export function buildNavInfrastructureTree<
	TNode extends NavTreeHost,
	TVm extends NavTreeVm
>({ hosts, vms, query }: BuildNavTreeInput<TNode, TVm>): NavInfrastructureTree<TNode, TVm> {
	const normalizedQuery = query.trim();
	const isSearching = normalizedQuery.length > 0;
	const needle = normalizedQuery.toLowerCase();

	const hostIds = new Set(hosts.map((host) => host.id));
	const vmsByHost = new Map<string, TVm[]>();
	const unassignedVms: TVm[] = [];

	for (const vm of vms) {
		const nodeId = vm.nodeId ?? '';
		if (nodeId !== '' && hostIds.has(nodeId)) {
			const list = vmsByHost.get(nodeId);
			if (list) {
				list.push(vm);
			} else {
				vmsByHost.set(nodeId, [vm]);
			}
		} else {
			unassignedVms.push(vm);
		}
	}

	const hostBranches: NavTreeHostBranch<TNode, TVm>[] = [];
	for (const host of hosts) {
		const hostVms = vmsByHost.get(host.id) ?? [];
		if (!isSearching) {
			hostBranches.push({ host, vms: hostVms });
			continue;
		}
		if (nameMatches(host.name, needle)) {
			hostBranches.push({ host, vms: hostVms });
			continue;
		}
		const matchingVms = hostVms.filter((vm) => nameMatches(vm.name, needle));
		if (matchingVms.length > 0) {
			hostBranches.push({ host, vms: matchingVms });
		}
	}

	let unassigned: NavTreeUnassignedBranch<TVm> | null = null;
	if (unassignedVms.length > 0) {
		const visibleUnassigned = isSearching
			? unassignedVms.filter((vm) => nameMatches(vm.name, needle))
			: unassignedVms;
		if (visibleUnassigned.length > 0) {
			unassigned = { key: UNASSIGNED_BRANCH_KEY, vms: visibleUnassigned };
		}
	}

	const visibleVmCount =
		hostBranches.reduce((total, branch) => total + branch.vms.length, 0) +
		(unassigned?.vms.length ?? 0);

	return {
		hosts: hostBranches,
		unassigned,
		normalizedQuery,
		isSearching,
		totalHostCount: hosts.length,
		totalVmCount: vms.length,
		visibleVmCount,
		hasMatches: hostBranches.length > 0 || unassigned !== null,
		hasInventory: hosts.length > 0 || vms.length > 0
	};
}

/**
 * Resolve branch expansion. While a search is active every branch defaults to
 * expanded so retained ancestors expose their matches; an explicit search-time
 * toggle can still collapse it. Clearing the search falls back to the normal
 * user-controlled map without having mutated it.
 */
export function isNavTreeExpanded(
	openGroups: Record<string, boolean>,
	expansionKey: string,
	isSearching: boolean,
	searchOverrides: Record<string, boolean> = {}
): boolean {
	if (isSearching) return searchOverrides[expansionKey] ?? true;
	return openGroups[expansionKey] ?? true;
}

export type NavTreeEmptyKind =
	| 'loading'
	| 'error'
	| 'search-empty'
	| 'inventory-empty'
	| null;

export interface NavTreeStateInput {
	loading: boolean;
	loaded: boolean;
	error: string | null;
	hostCount: number;
	vmCount: number;
	isSearching: boolean;
	hasMatches: boolean;
}

/**
 * Classify which exclusive tree-level state should replace the tree, if any.
 * A failed refresh with previously loaded inventory returns null so the stale
 * tree stays visible while the caller surfaces the error separately.
 */
export function classifyNavTreeState({
	loading,
	loaded,
	error,
	hostCount,
	vmCount,
	isSearching,
	hasMatches
}: NavTreeStateInput): NavTreeEmptyKind {
	const inventoryCount = hostCount + vmCount;
	if (loading && !loaded) return 'loading';
	if (error && (!loaded || inventoryCount === 0)) return 'error';
	if (isSearching && !hasMatches) return 'search-empty';
	if (!isSearching && loaded && !error && inventoryCount === 0) {
		return 'inventory-empty';
	}
	return null;
}
