import type { ValidationResult } from '#lib/bff/architectures.ts';

export type YamlEditorPending = 'validate' | 'save';

/**
 * Controller-owned expert YAML editor state.
 *
 * Keeping the draft and last diagnostics here (rather than inside the mounted
 * editor component) means navigating from a diagnostic link to the canvas and
 * back never discards unsaved edits or validation results.
 */
export class YamlEditorState {
	editing = $state(false);
	draft = $state('');
	result = $state<ValidationResult | null>(null);
	pending = $state<YamlEditorPending | null>(null);
	error = $state<string | null>(null);
	private runToken = 0;

	open(initialYaml: string) {
		this.runToken += 1;
		this.editing = true;
		this.draft = initialYaml;
		this.result = null;
		this.pending = null;
		this.error = null;
	}

	reset() {
		this.runToken += 1;
		this.editing = false;
		this.draft = '';
		this.result = null;
		this.pending = null;
		this.error = null;
	}

	close() {
		this.editing = false;
	}

	setDraft(value: string) {
		this.draft = value;
	}

	async run(
		kind: YamlEditorPending,
		request: (yaml: string) => Promise<ValidationResult>
	): Promise<void> {
		if (this.pending) return;
		const token = this.runToken;
		this.pending = kind;
		this.error = null;
		try {
			const result = await request(this.draft);
			if (token !== this.runToken) return;
			this.result = result;
		} catch (err) {
			if (token !== this.runToken) return;
			this.error = err instanceof Error ? err.message : 'YAML request failed';
		} finally {
			if (token === this.runToken) this.pending = null;
		}
	}
}
