import type { ShellTone } from '#lib/shell/app-shell.ts';

export function nodeDetailTone(status: string): ShellTone {
	const s = status.toLowerCase();
	if (['healthy', 'ready', 'active', 'online'].includes(s)) return 'healthy';
	if (['warning', 'maintenance', 'draining', 'starting', 'paused'].includes(s)) return 'warning';
	return ['degraded', 'offline', 'failed', 'error'].includes(s) ? 'failed' : 'unknown';
}

export const nodeVmColumns = [
	{ key: 'name', label: 'Instance' },
	{ key: 'power_state', label: 'Power state', align: 'center' as const },
	{ key: 'health', label: 'Health', align: 'center' as const },
	{ key: 'cpu', label: 'Allocated vCPUs', align: 'right' as const },
	{ key: 'memory', label: 'Allocated memory', align: 'right' as const }
];
