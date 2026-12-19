import { describe, expect, it } from 'vitest';
import { extractVariables, highlightYAML } from './cloudinit-helpers.ts';

describe('cloud-init preview helpers', () => {
	it('emits semantic highlighter classes instead of fixed palette utilities', () => {
		const html = highlightYAML(
			"#cloud-config\nhostname: 'node-1'\nmtu: 1500\nuser: {{.User}}\n"
		);

		expect(html).toContain(
			'<span class="yaml-comment text-(--sidebar-text-muted)">#cloud-config</span>'
		);
		expect(html).toContain(
			'<span class="yaml-key text-(--sidebar-info-text)">hostname</span>'
		);
		expect(html).toContain(
			'<span class="yaml-string text-(--sidebar-success-text)">\'node-1\'</span>'
		);
		expect(html).toContain(
			'<span class="yaml-number text-(--sidebar-warning-text)">1500</span>'
		);
		expect(html).toContain(
			'<span class="yaml-variable text-(--sidebar-danger-text)">{{.User}}</span>'
		);
		expect(html).not.toMatch(/text-(?:neutral|sky|emerald|amber|pink)-/);
	});

	it('escapes HTML while extracting template variables', () => {
		expect(highlightYAML('<script>')).toContain('&lt;script&gt;');
		expect(extractVariables('a {{.One}} b {{.Two}} c {{.One}}')).toEqual(['One', 'Two']);
	});
});
