/**
 * Operator vocabulary for the CHV WebUI.
 *
 * One canonical, familiar word per resource and action. API identifiers and
 * URLs remain stable (`/nodes`, `/vms`, `/clusters`, ...) — this module only
 * governs operator-facing copy. Expert concepts (storage backend classes,
 * hypervisor flags, VXLAN, KVM, ...) stay available as secondary detail but
 * are never the primary label.
 *
 * See docs/specs/adr/048-webui-navigation-revised.md and
 * docs/specs/spec/webui-information-architecture.md.
 */

export type VocabularyKey =
	| 'cloud'
	| 'host'
	| 'instance'
	| 'volume'
	| 'network'
	| 'image'
	| 'task'
	| 'event'
	| 'alert';

export interface VocabularyTerm {
	singular: string;
	plural: string;
	/** One-line meaning shown in list descriptions and docs. */
	meaning: string;
	/** Existing API/URL identifiers that stay unchanged for compatibility. */
	apiIdentifiers: string[];
	/** Familiar synonyms operators may search for. */
	searchSynonyms: string[];
}

export const OPERATOR_VOCABULARY: Record<VocabularyKey, VocabularyTerm> = {
	cloud: {
		singular: 'Cloud',
		plural: 'Clouds',
		meaning: 'A logical grouping of hosts in a datacenter.',
		apiIdentifiers: ['cluster', 'clusters', 'fabric'],
		searchSynonyms: ['cluster', 'clusters', 'datacenter', 'dc', 'fabric']
	},
	host: {
		singular: 'Host',
		plural: 'Hosts',
		meaning: 'A physical compute host enrolled in a cloud.',
		apiIdentifiers: ['node', 'nodes'],
		searchSynonyms: ['node', 'nodes', 'server', 'machine', 'hypervisor']
	},
	instance: {
		singular: 'Instance',
		plural: 'Instances',
		meaning: 'A virtual machine sized with vCPUs and allocated memory.',
		apiIdentifiers: ['vm', 'vms', 'workload'],
		searchSynonyms: ['vm', 'vms', 'virtual machine', 'workload', 'workspace', 'guest']
	},
	volume: {
		singular: 'Volume',
		plural: 'Volumes',
		meaning: 'A persistent block volume attached to an instance by a volume ID.',
		apiIdentifiers: ['volume', 'volumes', 'storage'],
		searchSynonyms: ['volume', 'volumes', 'disk', 'block device', 'storage']
	},
	network: {
		singular: 'Network',
		plural: 'Networks',
		meaning: 'A virtual network segment with an address scope and exposure policy.',
		apiIdentifiers: ['network', 'networks', 'fabric'],
		searchSynonyms: ['network', 'networks', 'subnet', 'segment', 'fabric', 'vlan', 'vxlan']
	},
	image: {
		singular: 'Image',
		plural: 'Images',
		meaning: 'A reusable OS image or template used when creating an instance.',
		apiIdentifiers: ['image', 'images', 'template', 'templates'],
		searchSynonyms: ['image', 'images', 'template', 'templates', 'iso', 'artifact']
	},
	task: {
		singular: 'Task',
		plural: 'Tasks',
		meaning: 'A mutation operation: changes desired state and records who requested it, duration, and failures.',
		apiIdentifiers: ['task', 'tasks', 'operation', 'operations', 'mutation'],
		searchSynonyms: ['task', 'tasks', 'operation', 'operations', 'job', 'action']
	},
	event: {
		singular: 'Event',
		plural: 'Events',
		meaning: 'An immutable audit/record of something observed or reported by the control plane.',
		apiIdentifiers: ['event', 'events', 'audit'],
		searchSynonyms: ['event', 'events', 'audit', 'log', 'record']
	},
	alert: {
		singular: 'Alert',
		plural: 'Alerts',
		meaning: 'A rule-driven notification with severity, acknowledgment, and silence state.',
		apiIdentifiers: ['alert', 'alerts', 'incident'],
		searchSynonyms: ['alert', 'alerts', 'warning', 'incident', 'notification']
	}
};

/** Task vs audit/Event distinction shown wherever the two could be confused. */
export const TASK_VS_AUDIT_COPY = {
	task: 'Tasks are mutation operations — they change desired state.',
	event: 'Events are audit records — they describe what happened or was observed.',
	distinction: 'Tasks are mutation operations; Events are audit records of what happened or was observed.'
};

/** Progressive-depth labels used by headers and detail sections. */
export const PROGRESSIVE_DEPTH = {
	overview: 'Overview',
	operationalDetail: 'Operational detail',
	expertDetail: 'Expert detail'
} as const;

/** Copy for actions or capabilities that this release does not support. */
export const SUPPORTED_CAPABILITY_COPY = {
	unavailableInRelease: 'Not available in this release',
	unavailableReason: 'This control plane does not expose this action yet.'
};

/** Familiar metric labels with explicit unit/scope. */
export const METRIC_LABELS = {
	vcpus: 'vCPUs',
	allocatedMemory: 'Allocated memory',
	memoryCapacity: 'Memory capacity',
	cpuCapacity: 'CPU capacity',
	cpuUsage: 'CPU usage',
	memoryUsage: 'Memory usage',
	storageUsage: 'Storage usage',
	storageCapacity: 'Storage capacity',
	requestedBy: 'Requested by',
	lastTask: 'Last task',
	duration: 'Duration',
	started: 'Started',
	occurred: 'Occurred',
	size: 'Size',
	attachedInstance: 'Attached instance',
	host: 'Host',
	cloud: 'Cloud',
	publicExposure: 'Public exposure'
} as const;

/** Familiar action labels shared by buttons, dialogs, and menus. */
export const ACTION_LABELS = {
	createInstance: 'Create instance',
	startInstance: 'Start instance',
	pauseInstance: 'Pause instance',
	resumeInstance: 'Resume instance',
	shutdownInstance: 'Shutdown instance',
	powerOffInstance: 'Power off instance',
	restartInstance: 'Restart instance',
	migrateInstance: 'Migrate instance',
	injectNmi: 'Inject NMI',
	deleteInstance: 'Delete instance',
	updateInstanceMetadata: 'Update instance metadata',
	createVolume: 'Create volume',
	createNetwork: 'Create network',
	importImage: 'Import image',
	createTemplate: 'Create template',
	addCloudInitScript: 'Add cloud-init script',
	enterMaintenance: 'Enter maintenance',
	exitMaintenance: 'Exit maintenance',
	drainHost: 'Drain host',
	pauseScheduling: 'Pause scheduling',
	resumeScheduling: 'Resume scheduling',
	removeHost: 'Remove host',
	adjustQuota: 'Adjust quota',
	refresh: 'Refresh',
	viewTasks: 'View tasks',
	viewEvents: 'View events'
} as const;

/**
 * Terms that must stay accessible as secondary/expert detail rather than
 * being replaced. They are useful when a technical view is required.
 */
export const EXPERT_TERMS = [
	'storage class',
	'backend class',
	'placement policy',
	'VXLAN',
	'KVM',
	'NBD',
	'qcow2',
	'ceph',
	'iscsi',
	'Landlock',
	'nested virtualization',
	'huge pages'
] as const;

export interface QuickActionCopy {
	title: string;
	description: string;
	keywords: string[];
}

function searchTokens(value: string): string[] {
	return value
		.trim()
		.toLowerCase()
		.split(/[^a-z0-9]+/)
		.filter(Boolean);
}

/**
 * Search synonym expansion: maps a familiar or legacy query to the matching
 * glossary term so searching "VM" finds Instances and "node" finds Hosts.
 *
 * Matching is deliberately strict: only exact terms and whole tokens from the
 * glossary (`singular`, `plural`, `searchSynonyms`, `apiIdentifiers`) count.
 * Prose `meaning` copy is never matched, and one-character queries only match
 * an exact term. This keeps short or incidental substrings from lighting up
 * unrelated pages.
 */
export function searchSynonymKeys(query: string): VocabularyKey[] {
	const normalized = query.trim().toLowerCase();
	if (!normalized) return [];
	const queryTokens = searchTokens(normalized).filter((token) => token.length >= 2);
	const keys: VocabularyKey[] = [];

	for (const [key, term] of Object.entries(OPERATOR_VOCABULARY) as [
		VocabularyKey,
		VocabularyTerm
	][]) {
		const candidates = [
			term.singular,
			term.plural,
			...term.searchSynonyms,
			...term.apiIdentifiers
		]
			.map((candidate) => candidate.trim().toLowerCase())
			.filter(Boolean);

		const matched = candidates.some((candidate) => {
			if (candidate === normalized) return true;
			if (normalized.length < 2) return false;
			if (queryTokens.length === 0) return false;
			const candidateTokens = searchTokens(candidate);
			// Every token in a multi-word query must appear in the same
			// glossary candidate; otherwise a shared word like "machine"
			// would expand "virtual machine" to Hosts as well as Instances.
			return queryTokens.every((token) => candidateTokens.includes(token));
		});

		if (matched) {
			keys.push(key);
		}
	}

	return keys;
}
