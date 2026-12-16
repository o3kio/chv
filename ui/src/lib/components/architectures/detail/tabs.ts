export type ArchitectureTab =
	| 'overview'
	| 'yaml'
	| 'validation'
	| 'fleet'
	| 'plan'
	| 'drift'
	| 'netbox';

export const ARCHITECTURE_TABS: ReadonlyArray<{ id: ArchitectureTab; label: string }> = [
	{ id: 'overview', label: 'Overview' },
	{ id: 'yaml', label: 'YAML' },
	{ id: 'validation', label: 'Validation' },
	{ id: 'fleet', label: 'Fleet check' },
	{ id: 'plan', label: 'Plan' },
	{ id: 'drift', label: 'Drift' },
	{ id: 'netbox', label: 'NetBox' }
];
