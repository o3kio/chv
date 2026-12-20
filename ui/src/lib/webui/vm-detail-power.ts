import type { ShellTone } from '#lib/shell/app-shell.ts';
import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';

type VmSummary = VmDetailModel['summary'];

export function normalizeTone(status: string): ShellTone {
	const s = status.toLowerCase();
	if (['running', 'healthy', 'ready', 'active', 'online'].includes(s)) return 'healthy';
	if (['warning', 'maintenance', 'starting', 'stopping', 'paused', 'rebooting'].includes(s)) {
		return 'warning';
	}
	if (['failed', 'error', 'critical', 'crashed', 'deleting'].includes(s)) return 'failed';
	return 'unknown';
}

// #799: the reported power string everywhere it is displayed — the CP
// projection is qualified so it is never mistaken for an observation.
export function reportedPowerLabel(summary: VmSummary): string {
	const source = summary.power_state_source;
	if (source === 'observed' && !summary.observed_power_state) return 'Not observed';
	if (!summary.power_state) return 'Unknown';
	if (source && source !== 'observed') {
		return `${summary.power_state} (${source})`;
	}
	return summary.power_state;
}

// #799: only an observed state (or a real `Failed` authority signal) may
// get a healthy/failed tone. A desired projection must not look green.
export function statusTone(summary: VmSummary): ShellTone {
	const source = summary.power_state_source;
	if (source === 'observed' && !summary.observed_power_state) return 'unknown';
	if (source && source !== 'observed' && source !== 'authority') {
		return 'unknown';
	}
	return normalizeTone(summary.power_state);
}

// #799: control actions and the console must not be gated on the CP
// projection. Only an actual observation (or a real `Failed` authority
// signal) may enable shutdown/poweroff/restart/console.
export interface ActionPowerStateSource {
	observed_power_state?: string | null;
	power_state_source?: VmSummary['power_state_source'];
	power_state: string;
}

export function actionPowerState(summary: ActionPowerStateSource): string {
	if (summary.observed_power_state) return summary.observed_power_state;
	if (summary.power_state_source === 'authority') return summary.power_state;
	return 'Unknown';
}
