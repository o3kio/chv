import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative, sep } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
	ISSUE_1053_TARGETS,
	LEGACY_MAX_LINES,
	MAX_LINES,
	checkComponentSizes,
	countLines,
	svelteFiles
} from '../../../scripts/check-svelte-size.mjs';

const temporaryDirectories: string[] = [];

afterEach(() => {
	for (const directory of temporaryDirectories.splice(0)) {
		rmSync(directory, { recursive: true, force: true });
	}
});

describe('check-svelte-size', () => {
	it('accepts the limit boundary and rejects a new over-limit component', () => {
		expect(MAX_LINES).toBe(300);
		expect(checkComponentSizes([{ file: 'src/lib/New.svelte', lines: 300 }])).toEqual([]);
		expect(checkComponentSizes([{ file: 'src/lib/New.svelte', lines: 301 }])).toEqual([
			'src/lib/New.svelte: 301 lines (maximum 300)'
		]);
	});

	it('ratchets legacy components downward without allowing growth', () => {
		const file = 'src/lib/components/legacy/Large.svelte';
		const legacyMaxLines = { [file]: 320 };

		expect(checkComponentSizes([{ file, lines: 320 }], { legacyMaxLines })).toEqual([]);
		expect(checkComponentSizes([{ file, lines: 300 }], { legacyMaxLines })).toEqual([]);
		expect(checkComponentSizes([{ file, lines: 321 }], { legacyMaxLines })).toEqual([
			`${file}: 321 lines (legacy baseline 320; do not grow it)`
		]);
	});

	it('rejects an issue #1053 target if it appears on the allow-list', () => {
		const target = ISSUE_1053_TARGETS[0];
		expect(
			checkComponentSizes([{ file: target, lines: 250 }], {
				legacyMaxLines: { [target]: 400 }
			})
		).toEqual([`${target}: issue #1053 target must not be allow-listed`]);
	});

	it('counts lines with wc -l semantics, including a final newline', () => {
		const directory = mkdtempSync(join(tmpdir(), 'chv-svelte-size-'));
		temporaryDirectories.push(directory);
		const path = join(directory, 'Example.svelte');

		writeFileSync(path, '<script>\n\tconst ok = true;\n</script>\n');
		expect(countLines(path)).toBe(3);
		writeFileSync(path, '<script>\n\tconst ok = true;\n</script>');
		expect(countLines(path)).toBe(2);
	});

	it('finds .svelte files recursively', () => {
		const directory = mkdtempSync(join(tmpdir(), 'chv-svelte-size-'));
		temporaryDirectories.push(directory);
		writeFileSync(join(directory, 'Root.svelte'), '\n');
		writeFileSync(join(directory, 'ignored.ts'), '\n');
		const nested = join(directory, 'nested');
		mkdirSync(nested);
		writeFileSync(join(nested, 'Nested.svelte'), '\n');

		const found = svelteFiles(directory).map((path: string) => relative(directory, path));
		expect(found.sort()).toEqual(['Root.svelte', join('nested', 'Nested.svelte')].sort());
	});

	it('keeps every real issue #1053 target below the limit and off the allow-list', () => {
		const uiRoot = process.cwd();
		const files: string[] = svelteFiles(join(uiRoot, 'src'));
		const components: Array<{ file: string; lines: number }> = files.map((path) => ({
			file: relative(uiRoot, path).split(sep).join('/'),
			lines: countLines(path)
		}));

		for (const target of ISSUE_1053_TARGETS) {
			expect(LEGACY_MAX_LINES).not.toHaveProperty(target);
			expect(components.find((component) => component.file === target)?.lines).toBeLessThanOrEqual(
				MAX_LINES
			);
		}
		expect(checkComponentSizes(components)).toEqual([]);
	});
});