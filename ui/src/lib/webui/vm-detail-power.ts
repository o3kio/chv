import type { ShellTone } from '#lib/shell/app-shell.ts';
import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';

type VmSummary = VmDetailModel['summary'];

export interface PowerStatusSource {
	power_state?: string | null;
	observed_power_state?: string | null;
	power_state_source?: string | null;
}

export interface PowerPresentation {
	label: string;
	tone: ShellTone;
	value: string | null;
	source: string;
}

export function normalizeTone(status: string): ShellTone {
	const s = status.toLowerCase();
	if (['running', 'healthy', 'ready', 'active', 'online'].includes(s)) return 'healthy';
	if (
		[
			'warning',
			'maintenance',
			'starting',
			'stopping',
			'paused',
			'rebooting',
			'restarting',
			'deleting'
		].includes(s)
	) {
		return 'warning';
	}
	if (['failed', 'error', 'critical', 'crashed'].includes(s)) return 'failed';
	return 'unknown';
}

// #799 / epic #1175: resolve the visible label, tone, badge value and source
// together so they can never describe different states. The desired-first
// projection must not leak into an observed badge, and a missing observation
// must never fall back to the control-plane projection.
export function powerPresentation(summary: PowerStatusSource): PowerPresentation {
	const desired = summary.power_state?.trim() ?? '';
	const observed = summary.observed_power_state?.trim() ?? '';
	const source = summary.power_state_source?.trim().toLowerCase() ?? '';

	if (source === 'observed') {
		return observed
			? { label: observed, tone: normalizeTone(observed), value: observed, source: 'observed' }
			: { label: 'Not observed', tone: 'unknown', value: null, source: 'observed' };
	}
	if (source === 'desired') {
		return desired
			? { label: `${desired} (desired)`, tone: 'unknown', value: desired, source: 'desired' }
			: { label: 'Unknown', tone: 'unknown', value: null, source: 'desired' };
	}
	if (source === 'authority') {
		const authorityFailure = ['failed', 'error', 'crashed'].includes(desired.toLowerCase());
		return desired
			? {
					label: `${desired} (authority)`,
					tone: authorityFailure ? 'failed' : 'unknown',
					value: desired,
					source: 'authority'
				}
			: { label: 'Unknown', tone: 'unknown', value: null, source: 'authority' };
	}
	if (source === 'unknown') {
		return { label: 'Not observed', tone: 'unknown', value: null, source: 'unknown' };
	}
	if (source) {
		return desired
			? { label: `${desired} (${source})`, tone: 'unknown', value: desired, source }
			: { label: 'Not observed', tone: 'unknown', value: null, source };
	}
	// Legacy payload with no state source: an observation wins when present.
	// Without an observation the bare control-plane value has no provenance,
	// so it must not be rendered as an observed/projected power state.
	if (observed) {
		return { label: observed, tone: normalizeTone(observed), value: observed, source: 'observed' };
	}
	return { label: 'Not observed', tone: 'unknown', value: null, source: 'unknown' };
}

// #799: badge values for callers that still pass individual fields.
export function powerStatusValue(summary: PowerStatusSource): string | null {
	return powerPresentation(summary).value;
}

// #799: the reported power string everywhere it is displayed — the CP
// projection is qualified so it is never mistaken for an observation.
export function reportedPowerLabel(summary: VmSummary): string {
	return powerPresentation(summary).label;
}

// #799: only an observed state (or a real `Failed` authority signal) may
// get a healthy/failed tone. A desired projection must not look green.
export function statusTone(summary: VmSummary): ShellTone {
	return powerPresentation(summary).tone;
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
	const source = summary.power_state_source?.trim().toLowerCase() ?? '';
	const observed = summary.observed_power_state?.trim() ?? '';
	// Mirror powerPresentation's precedence so the displayed badge and the
	// enabled/disabled lifecycle actions can never disagree: an unknown
	// source never authorizes observation-dependent actions, and an authority
	// signal takes precedence over a conflicting observation.
	if (source === 'unknown') return 'Unknown';
	if (source === 'authority') return summary.power_state?.trim() || 'Unknown';
	if (observed) return observed;
	return 'Unknown';
}

/**
 * True while the VM is requested to run (or reports a starting/restarting
 * state) but has not yet been observed running. Used to keep the boot-log poll
 * active only during startup.
 */
export function isVmStarting(
	summary: ActionPowerStateSource & { desired_power_state?: string | null }
): boolean {
	const power = summary.power_state?.trim().toLowerCase() ?? '';
	const desired = summary.desired_power_state?.trim().toLowerCase() ?? '';
	const observed = summary.observed_power_state?.trim().toLowerCase() ?? '';
	const startingStates = ['starting', 'restarting', 'rebooting', 'booting'];
	if (startingStates.includes(observed)) return true;
	if (startingStates.includes(power)) return true;
	if (startingStates.includes(desired)) return true;
	return desired === 'running' && observed !== 'running' && observed !== 'paused';
}
