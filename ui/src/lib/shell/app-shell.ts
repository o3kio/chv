import {
	Activity,
	BellRing,
	Blocks,
	Box,
	HardDrive,
	House,
	Image,
	Network,
	Server,
	Settings,
	Wrench
} from 'lucide-svelte';
import { OPERATOR_VOCABULARY, TASK_VS_AUDIT_COPY } from './operator-vocabulary.ts';

export type ShellTone = 'healthy' | 'warning' | 'degraded' | 'failed' | 'unknown';

export interface PageDefinition {
	href: string;
	navLabel: string;
	title: string;
	eyebrow: string;
	description: string;
	icon: typeof House;
	aliases?: string[];
}

const pageDefinitions: PageDefinition[] = [
	{
		href: '/',
		navLabel: 'Overview',
		title: 'Overview',
		eyebrow: 'Overview',
		description:
			'Reported fleet state, running versus desired instances, active tasks, and alerts that need attention.',
		icon: House,
		// #447 review ruling 2 (2026-10-07): the former alias path
		// `/metrics` was shadowed by the control plane's matched admin
		// prometheus route on every hard load (F5/deep link → 401 or
		// prometheus text, the SPA redirect never ran) — renamed to a
		// non-colliding top-level segment.
		aliases: ['/observability']
	},
	{
		href: '/clusters',
		navLabel: 'Clouds',
		title: 'Clouds',
		eyebrow: 'Cloud inventory',
		description:
			'Cloud inventory, host enrollment, datacenter scope, and active tasks. API routes keep the `/clusters` identifier.',
		icon: Blocks
	},
	{
		href: '/nodes',
		navLabel: 'Hosts',
		title: 'Hosts',
		eyebrow: 'Host inventory',
		description:
			'Monitor host readiness, maintenance state, version skew, and reported capacity across your clouds.',
		icon: Server
	},
	{
		href: '/vms',
		navLabel: 'Instances',
		title: 'Instances',
		eyebrow: 'Instance inventory',
		description:
			'Jump into power state, health, placement, vCPUs, allocated memory, and the last task touching each instance.',
		icon: Box
	},
	{
		href: '/volumes',
		navLabel: OPERATOR_VOCABULARY.volume.plural,
		title: OPERATOR_VOCABULARY.volume.plural,
		eyebrow: 'Volume inventory',
		description:
			'Track attached volumes, capacity, health, backend class, and the last task that changed volume state. A volume is not a storage pool.',
		icon: HardDrive,
		aliases: ['/storage']
	},
	{
		href: '/networks',
		navLabel: 'Networks',
		title: 'Networks',
		eyebrow: 'Network inventory',
		description:
			'Monitor network scope, health, public exposure, and attached instances. Low-level data-plane details stay in expert detail.',
		icon: Network
	},
	{
		href: '/images',
		navLabel: 'Images',
		title: 'Images',
		eyebrow: 'Image library',
		description:
			'Manage reusable images and templates used to create instances without mixing them into runtime inventory.',
		icon: Image,
		aliases: ['/templates']
	},
	{
		href: '/tasks',
		navLabel: 'Tasks',
		title: 'Tasks',
		eyebrow: 'Mutation operations',
		description:
			TASK_VS_AUDIT_COPY.task +
			' See who requested each change, its resource scope, duration, and failure details.',
		icon: Activity,
		aliases: ['/operations']
	},
	{
		href: '/events',
		navLabel: 'Events',
		title: 'Events',
		eyebrow: 'Audit records',
		description:
			TASK_VS_AUDIT_COPY.event +
			' Filter by severity, resource, type, and state. Alerts and acknowledgement live under Alerts.',
		icon: Activity
	},
	{
		href: '/alerts',
		navLabel: 'Alerts',
		title: 'Alerts',
		eyebrow: 'Alerting',
		description:
			'Alert rules, incident lifecycle with acknowledgment and silence, and notification delivery records.',
		icon: BellRing
	},
	{
		href: '/maintenance',
		navLabel: 'Maintenance',
		title: 'Maintenance',
		eyebrow: 'Maintenance planning',
		description:
			'Coordinate maintenance windows and host draining without hiding the related tasks, events, and alerts.',
		icon: Wrench
	},
	{
		href: '/settings',
		navLabel: 'Settings',
		title: 'Settings',
		eyebrow: 'Settings and access',
		description:
			'Environment settings, users and access, hypervisor settings, and quotas within the control-plane boundary.',
		icon: Settings,
		aliases: ['/quotas']
	}
];

export function getTopLevelPageDefinitions(): PageDefinition[] {
	return pageDefinitions;
}

export function getPageDefinition(pathname: string): PageDefinition {
	const matched = pageDefinitions.find(
		(page) =>
			page.href !== '/' &&
			(pathname === page.href ||
				pathname.startsWith(`${page.href}/`) ||
				page.aliases?.some(
					(alias) => pathname === alias || pathname.startsWith(`${alias}/`)
				))
	);

	return matched ?? pageDefinitions[0];
}
