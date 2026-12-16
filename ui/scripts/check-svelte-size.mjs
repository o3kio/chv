#!/usr/bin/env node
/**
 * Guardrail for Svelte component size.
 *
 * New/non-legacy components must stay at or below 300 lines (matching
 * `wc -l`). The legacy allow-list below is a ratcheting baseline: a listed
 * component may shrink, but it may not grow. New violations fail CI through
 * `npm run check`.
 */
import { readdirSync, readFileSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const MAX_LINES = 300;

// Baseline for pre-existing violations only. The seven components refactored
// in issue #1053 are deliberately absent and must stay below the limit.
export const LEGACY_MAX_LINES = {
	'src/lib/components/architectures/dashboard/ImportYamlDialog.svelte': 365,
	'src/lib/components/architectures/dashboard/ArchitectureMetaPanel.svelte': 319,
	'src/lib/components/architectures/drift/DriftReportPanel.svelte': 310,
	'src/lib/components/events/EventList.svelte': 335,
	'src/lib/components/networks/CreateNetworkModal.svelte': 307,
	'src/lib/components/shared/CloudInitEditor.svelte': 312,
	'src/lib/components/shared/FilterBar.svelte': 373,
	'src/lib/components/shell/NavInfrastructureTree.svelte': 338,
	'src/lib/components/shell/SidebarNav.svelte': 346,
	'src/lib/components/vms/CreateFromTemplate.svelte': 320,
	'src/lib/components/vms/CreateVMModal.svelte': 334,
	'src/lib/components/alerts/RuleEditorDialog.svelte': 312,
	'src/routes/+page.svelte': 305,
	'src/routes/clusters/+page.svelte': 309,
	'src/routes/clusters/[id]/+page.svelte': 306,
	'src/routes/events/+page.svelte': 333,
	'src/routes/login/+page.svelte': 385,
	'src/routes/networks/+page.svelte': 325,
	'src/routes/networks/[id]/+page.svelte': 303,
	'src/routes/quotas/+page.svelte': 345,
	'src/routes/templates/+page.svelte': 320,
	'src/routes/volumes/+page.svelte': 320,
	'src/routes/architectures/[id]/runs/[run_id]/+page.svelte': 308
};

export const ISSUE_1053_TARGETS = [
	'src/routes/architectures/[id]/+page.svelte',
	'src/lib/components/vms/VmConsole.svelte',
	'src/routes/volumes/[id]/+page.svelte',
	'src/lib/components/vms/VmSnapshots.svelte',
	'src/routes/vms/[id]/+page.svelte',
	'src/routes/change-password/+page.svelte',
	'src/lib/components/shell/SearchModal.svelte'
];

export function countLines(path) {
	// `wc -l` counts newline bytes, so a trailing newline does not add a line.
	return readFileSync(path, 'utf8').split('\n').length - 1;
}

export function svelteFiles(directory) {
	return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
		const path = join(directory, entry.name);
		if (entry.isDirectory()) return svelteFiles(path);
		return entry.isFile() && entry.name.endsWith('.svelte') ? [path] : [];
	});
}

/**
 * Evaluate `{ file, lines }` entries and return human-readable violations.
 * Pure so the guard's threshold, ratcheting, and target-allow-list behavior
 * can be unit tested without mutating the repository.
 */
/**
 * @param {Array<{ file: string, lines: number }>} components
 * @param {{
 *   maxLines?: number,
 *   legacyMaxLines?: Record<string, number>,
 *   targets?: string[]
 * }} [options]
 */
export function checkComponentSizes(
	components,
	{
		maxLines = MAX_LINES,
		legacyMaxLines = LEGACY_MAX_LINES,
		targets = ISSUE_1053_TARGETS
	} = {}
) {
	const violations = [];

	for (const { file, lines } of components) {
		const legacyMax = legacyMaxLines[file];
		if (legacyMax !== undefined) {
			if (lines > legacyMax) {
				violations.push(
					`${file}: ${lines} lines (legacy baseline ${legacyMax}; do not grow it)`
				);
			}
			continue;
		}

		if (lines > maxLines) {
			violations.push(`${file}: ${lines} lines (maximum ${maxLines})`);
		}
	}

	for (const file of targets) {
		if (legacyMaxLines[file] !== undefined) {
			violations.push(`${file}: issue #1053 target must not be allow-listed`);
		}
	}

	return violations;
}

function main() {
	const UI_ROOT = fileURLToPath(new URL('..', import.meta.url));
	const SRC_ROOT = join(UI_ROOT, 'src');
	const files = svelteFiles(SRC_ROOT);
	const components = files.map((path) => ({
		file: relative(UI_ROOT, path).split(sep).join('/'),
		lines: countLines(path)
	}));
	const violations = checkComponentSizes(components);

	if (violations.length > 0) {
		console.error(`Svelte size guard failed (${violations.length} violation(s)):`);
		for (const violation of violations) console.error(`  - ${violation}`);
		console.error('\nExtract a focused component/helper or reduce the file below 300 lines.');
		process.exit(1);
	}

	console.log(
		`Svelte size guard passed: ${components.length} components, ${Object.keys(LEGACY_MAX_LINES).length} ratcheting legacy entries.`
	);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	main();
}