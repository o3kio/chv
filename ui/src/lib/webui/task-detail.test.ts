import { describe, expect, it } from 'vitest';
import {
	classifyTaskLoadError,
	formatTaskDuration,
	formatTaskTimestamp,
	MAX_RELATED_EVENTS,
	normalizeTaskGetResponse,
	paginateRelatedEvents,
	sanitizeDiagnosticText,
	canLinkTaskTarget
} from './task-detail';

const baseDetail = {
	task_id: 'task-1',
	status: 'Failed',
	operation: 'CreateVm',
	resource_kind: 'vm',
	resource_id: 'vm-1',
	resource_name: 'web-1',
	actor: 'admin',
	started_unix_ms: 1_700_000_000_000,
	finished_unix_ms: 1_700_000_005_000,
	error_code: 'AGENT_REJECTED',
	error_message: 'vm.sock refused boot'
};

describe('task-get response normalization', () => {
	it('normalizes the { detail } contract and keeps recorded fields', () => {
		const normalized = normalizeTaskGetResponse({ detail: baseDetail });
		expect(normalized).toMatchObject({
			task_id: 'task-1',
			status: 'Failed',
			operation: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			resource_name: 'web-1',
			actor: 'admin',
			started_unix_ms: 1_700_000_000_000,
			finished_unix_ms: 1_700_000_005_000,
			error_code: 'AGENT_REJECTED',
			error_message: 'vm.sock refused boot',
			related_events: []
		});
	});

	it('rejects malformed, missing-detail, or mismatched-id responses without inventing a task', () => {
		expect(normalizeTaskGetResponse(null)).toBeNull();
		expect(normalizeTaskGetResponse({})).toBeNull();
		expect(normalizeTaskGetResponse({ detail: null })).toBeNull();
		expect(normalizeTaskGetResponse({ detail: { status: 'Failed' } })).toBeNull();
		expect(normalizeTaskGetResponse({ detail: baseDetail }, 'task-other')).toBeNull();
	});

	it('drops uncatalogued authorization and environment fields', () => {
		const normalized = normalizeTaskGetResponse({
			detail: {
				...baseDetail,
				authorization: 'Bearer super-secret-token',
				credentials: { password: 'hunter2' },
				environment: { PATH: '/usr/bin', CHV_SECRET: 'top-secret' }
			}
		});
		expect(normalized).not.toBeNull();
		const serialized = JSON.stringify(normalized);
		expect(serialized).not.toContain('super-secret-token');
		expect(serialized).not.toContain('hunter2');
		expect(serialized).not.toContain('CHV_SECRET');
		expect(serialized).not.toContain('/usr/bin');
	});

	it('redacts credentials and raw environment dumps from diagnostics while preserving complete non-sensitive text', () => {
		const longPrefix = 'prefix-marker ' + 'diagnostic detail '.repeat(160);
		const longSuffix = ' suffix-marker';
		const raw = [
			longPrefix,
			'password=hunter2',
			'Authorization: Bearer abcdef123456',
			'https://user:pass@example.test/path',
			'PATH=/usr/local/sbin:/usr/local/bin',
			'HOME=/root',
			'CHV_SESSION_TOKEN=session-secret',
			longSuffix
		].join('\n');
		const cleaned = sanitizeDiagnosticText(raw);
		expect(cleaned).not.toBeNull();
		expect(cleaned!).toContain('prefix-marker');
		expect(cleaned!).toContain('suffix-marker');
		expect(cleaned!).toContain('diagnostic detail');
		expect(cleaned!.length).toBeGreaterThan(2000);
		expect(cleaned).not.toContain('hunter2');
		expect(cleaned).not.toContain('abcdef123456');
		expect(cleaned).not.toContain('user:pass');
		expect(cleaned).not.toContain('/usr/local/sbin');
		expect(cleaned).not.toContain('/root');
		expect(cleaned).not.toContain('session-secret');

		const normalized = normalizeTaskGetResponse({
			detail: { ...baseDetail, error_message: raw, failure_summary: 'password=summary-secret' }
		});
		expect(normalized?.error_message).toBe(cleaned);
		expect(normalized?.error_message?.length).toBeGreaterThan(2000);
		expect(normalized?.failure_summary).not.toContain('summary-secret');
	});

	it('redacts JSON-formatted environment dumps and all credential-bearing keys', () => {
		const jsonEnv = 'failure context {"environment": {"PATH": "/usr/bin", "HOME": "/root", "CHV_SECRET": "top-secret"}}';
		const cleanedEnv = sanitizeDiagnosticText(jsonEnv);
		expect(cleanedEnv).toContain('failure context');
		expect(cleanedEnv).toContain('[redacted environment]');
		expect(cleanedEnv).not.toContain('/usr/bin');
		expect(cleanedEnv).not.toContain('top-secret');
		expect(sanitizeDiagnosticText('failure context {"PATH": "/usr/bin", "HOME": "/root"}')).toBe(
			'failure context [redacted environment]'
		);
		const mixed = sanitizeDiagnosticText(
			'{"password": "json-secret", "api_key": "key-secret", "authorization": "Bearer token-secret"}'
		);
		expect(mixed).not.toContain('json-secret');
		expect(mixed).not.toContain('key-secret');
		expect(mixed).not.toContain('token-secret');
	});

	it('redacts lowercase env dumps, structured YAML, prefixed assignments, bullets, and short bearer values', () => {
		const envLine = sanitizeDiagnosticText('context before\nenv PATH=/usr/bin HOME=/root\ncontext after');
		expect(envLine).toContain('context before');
		expect(envLine).toContain('context after');
		expect(envLine).toContain('[redacted environment entry]');
		expect(envLine).not.toContain('/usr/bin');
		expect(envLine).not.toContain('/root');

		const yamlEnv = sanitizeDiagnosticText(
			'failure context\nenvironment:\n  PATH: /usr/bin\n  HOME: /root\nnext line stays'
		);
		expect(yamlEnv).toContain('failure context');
		expect(yamlEnv).toContain('[redacted environment]');
		expect(yamlEnv).toContain('next line stays');
		expect(yamlEnv).not.toContain('PATH');
		expect(yamlEnv).not.toContain('/usr/bin');
		expect(yamlEnv).not.toContain('/root');

		const prefixed = sanitizeDiagnosticText(
			'environment=PATH=/usr/bin HOME=/root\n- PATH=/usr/local/bin:/usr/bin\n- HOME=/root'
		);
		expect(prefixed).not.toContain('/usr/bin');
		expect(prefixed).not.toContain('/usr/local/bin');
		expect(prefixed).not.toContain('/root');

		expect(sanitizeDiagnosticText('Bearer abcde')).toBe('Bearer [redacted]');
		const shortBearer = sanitizeDiagnosticText(
			'context Authorization: Bearer abcde suffix-marker'
		);
		expect(shortBearer).toContain('[redacted]');
		expect(shortBearer).not.toContain('abcde');
	});

	it('redacts lowercase env assignments, same-indent YAML sequences, Kubernetes env blocks, and blank lines inside env blocks', () => {
		const lowercase = sanitizeDiagnosticText(
			'proxy config\nhttp_proxy=http://proxy:3128\nhttps_proxy=http://proxy:3128\npath=/usr/local/bin\nnext line stays'
		);
		expect(lowercase).toContain('proxy config');
		expect(lowercase).toContain('next line stays');
		expect(lowercase).toMatch(/\[redacted environment/);
		expect(lowercase).not.toContain('proxy:3128');
		expect(lowercase).not.toContain('/usr/local/bin');

		const sameIndentSequence = sanitizeDiagnosticText(
			'failure context\nenvironment:\n- PATH: /usr/bin\n- HOME: /root\nnext line stays'
		);
		expect(sameIndentSequence).toContain('failure context');
		expect(sameIndentSequence).toContain('next line stays');
		expect(sameIndentSequence).not.toContain('PATH');
		expect(sameIndentSequence).not.toContain('HOME');
		expect(sameIndentSequence).not.toContain('/usr/bin');
		expect(sameIndentSequence).not.toContain('/root');

		const kubernetesEnv = sanitizeDiagnosticText(
			'pod spec\nenv:\n  - name: DB_PASSWORD\n    value: hunter2\n\n  - name: MODE\n    value: production\nports:\n  - containerPort: 80'
		);
		expect(kubernetesEnv).toContain('pod spec');
		expect(kubernetesEnv).toContain('containerPort: 80');
		expect(kubernetesEnv).toContain('[redacted environment]');
		expect(kubernetesEnv).not.toContain('DB_PASSWORD');
		expect(kubernetesEnv).not.toContain('hunter2');
		expect(kubernetesEnv).not.toContain('MODE');
		expect(kubernetesEnv).not.toContain('production');

		const blankLineInEnv = sanitizeDiagnosticText(
			'failure context\nenvironment:\n  PATH: /usr/bin\n\n  HOME: /root\nnext line stays'
		);
		expect(blankLineInEnv).toContain('failure context');
		expect(blankLineInEnv).toContain('next line stays');
		expect(blankLineInEnv).toContain('\n\n');
		expect(blankLineInEnv).not.toContain('PATH');
		expect(blankLineInEnv).not.toContain('HOME');
		expect(blankLineInEnv).not.toContain('/usr/bin');
		expect(blankLineInEnv).not.toContain('/root');
	});

	it('preserves ordinary diagnostic key=value lines while redacting real env assignments', () => {
		const diagnostics = 'code=ECONNREFUSED\nstatus=503\nretry=yes';
		expect(sanitizeDiagnosticText(diagnostics)).toBe(diagnostics);

		const mixed = sanitizeDiagnosticText(
			[
				'request failed code=ECONNREFUSED status=503 retry=yes',
				'http_proxy=http://proxy:3128',
				'path=/usr/local/bin',
				'PATH=/usr/bin',
				'password=hunter2',
				'retry=yes'
			].join('\n')
		);
		expect(mixed).toContain('request failed code=ECONNREFUSED status=503 retry=yes');
		expect(mixed).toContain('retry=yes');
		expect(mixed).not.toContain('proxy:3128');
		expect(mixed).not.toContain('/usr/local/bin');
		expect(mixed).not.toContain('/usr/bin');
		expect(mixed).not.toContain('hunter2');
	});

	it('redacts Kubernetes list-form env blocks, inline flow lists, and JSON-style env arrays', () => {
		const listEnv = sanitizeDiagnosticText(
			[
				'pod spec',
				'containers:',
				'  - env:',
				'      - name: DB_PASSWORD',
				'        value: hunter2',
				'  - name: app',
				'    image: web:1',
				'next line stays'
			].join('\n')
		);
		expect(listEnv).toContain('pod spec');
		expect(listEnv).toContain('name: app');
		expect(listEnv).toContain('image: web:1');
		expect(listEnv).toContain('next line stays');
		expect(listEnv).toContain('[redacted environment]');
		expect(listEnv).not.toContain('DB_PASSWORD');
		expect(listEnv).not.toContain('hunter2');

		const topLevelListEnv = sanitizeDiagnosticText(
			[
				'pod spec',
				'- env:',
				'  - name: SECRET_TOKEN',
				'    value: top-secret',
				'next line stays'
			].join('\n')
		);
		expect(topLevelListEnv).toContain('pod spec');
		expect(topLevelListEnv).toContain('next line stays');
		expect(topLevelListEnv).not.toContain('SECRET_TOKEN');
		expect(topLevelListEnv).not.toContain('top-secret');

		const inlineList = sanitizeDiagnosticText(
			'failure context\nenv: [{name: DB_PASSWORD, value: hunter2}, {name: MODE, value: production}]\nnext line stays'
		);
		expect(inlineList).toContain('failure context');
		expect(inlineList).toContain('next line stays');
		expect(inlineList).toContain('[redacted environment]');
		expect(inlineList).not.toContain('DB_PASSWORD');
		expect(inlineList).not.toContain('hunter2');
		expect(inlineList).not.toContain('MODE');
		expect(inlineList).not.toContain('production');

		const inlineListDash = sanitizeDiagnosticText(
			'pod spec\n- env: [{name: DB_PASSWORD, value: hunter2}]\nnext line stays'
		);
		expect(inlineListDash).toContain('pod spec');
		expect(inlineListDash).toContain('next line stays');
		expect(inlineListDash).not.toContain('DB_PASSWORD');
		expect(inlineListDash).not.toContain('hunter2');

		const jsonArray = sanitizeDiagnosticText(
			'failure context {"env": [{"name": "DB_PASSWORD", "value": "hunter2"}, {"name": "MODE", "value": "production"}]} suffix'
		);
		expect(jsonArray).toContain('failure context');
		expect(jsonArray).toContain('suffix');
		expect(jsonArray).toContain('[redacted environment]');
		expect(jsonArray).not.toContain('DB_PASSWORD');
		expect(jsonArray).not.toContain('hunter2');
		expect(jsonArray).not.toContain('MODE');
		expect(jsonArray).not.toContain('production');

		const multilineJsonArray = sanitizeDiagnosticText(
			[
				'{',
				'  "env": [',
				'    {"name": "DB_PASSWORD", "value": "hunter2"},',
				'    {"name": "MODE", "value": "production"}',
				'  ]',
				'}'
			].join('\n')
		);
		expect(multilineJsonArray).toContain('[redacted environment]');
		expect(multilineJsonArray).not.toContain('DB_PASSWORD');
		expect(multilineJsonArray).not.toContain('hunter2');
		expect(multilineJsonArray).not.toContain('MODE');
		expect(multilineJsonArray).not.toContain('production');
	});

	it('redacts sensitive credentials recursively in nested JSON objects, arrays, and mixed keys', () => {
		const nested = sanitizeDiagnosticText('{"config": {"token": "abc"}}');
		expect(nested).not.toContain('abc');
		expect(nested).toContain('"config"');
		expect(nested).toContain('"token"');
		expect(nested).toContain('[redacted]');

		const mixed = sanitizeDiagnosticText(
			'{"password":"p","nested":{"token":"t"},"items":[{"secret":"s"},{"note":"keep"}],"status":"ok"}'
		);
		expect(mixed).not.toContain('"p"');
		expect(mixed).not.toContain('"t"');
		expect(mixed).not.toContain('"s"');
		expect(mixed).toContain('"note":"keep"');
		expect(mixed).toContain('"status":"ok"');
		expect(mixed).not.toContain(':"p"');
		expect(mixed).not.toContain(':"t"');
		expect(mixed).not.toContain(':"s"');

		const nestedEnv = sanitizeDiagnosticText(
			'{"config":{"env":{"PATH":"/usr/bin","CHV_SECRET":"top-secret"}},"state":"running"}'
		);
		expect(nestedEnv).not.toContain('/usr/bin');
		expect(nestedEnv).not.toContain('top-secret');
		expect(nestedEnv).toContain('"config"');
		expect(nestedEnv).toContain('"state":"running"');
		expect(nestedEnv).toContain('[redacted environment]');

		const multiline = sanitizeDiagnosticText(
			['{', '  "auth": {', '    "credentials": {', '      "password": "deep-secret"', '    },', '    "mode": "oauth"', '  }', '}'].join('\n')
		);
		expect(multiline).not.toContain('deep-secret');
		expect(multiline).toContain('"mode": "oauth"');
	});

	it('redacts YAML-colon lowercase/proxy/path env assignments but preserves ordinary diagnostics', () => {
		const diagnostics = 'code: ECONNREFUSED\nstatus: 503\nretry: yes';
		expect(sanitizeDiagnosticText(diagnostics)).toBe(diagnostics);

		const yamlLines = sanitizeDiagnosticText(
			'proxy config\nhttp_proxy: http://proxy:3128\nhttps_proxy: https://proxy:8443\npath: /usr/local/bin\n- PATH: /usr/bin\nnext line stays'
		);
		expect(yamlLines).toContain('proxy config');
		expect(yamlLines).toContain('next line stays');
		expect(yamlLines).toMatch(/\[redacted environment/);
		expect(yamlLines).not.toContain('proxy:3128');
		expect(yamlLines).not.toContain('proxy:8443');
		expect(yamlLines).not.toContain('/usr/local/bin');
		expect(yamlLines).not.toContain('/usr/bin');

		const envBlock = sanitizeDiagnosticText(
			'failure context\nenvironment:\n  http_proxy: http://proxy:3128\n  path: /usr/local/bin\nnext line stays'
		);
		expect(envBlock).toContain('next line stays');
		expect(envBlock).not.toContain('proxy:3128');
		expect(envBlock).not.toContain('/usr/local/bin');
	});

	it('keeps hyphenated labels intact and preserves closing delimiters/punctuation around secret values', () => {
		expect(sanitizeDiagnosticText('my-env: {a: b}')).toBe('my-env: {a: b}');
		expect(sanitizeDiagnosticText('my-environment: {a: b}')).toBe('my-environment: {a: b}');
		expect(sanitizeDiagnosticText('{"my-env": {"token": "abc"}}')).toBe(
			'{"my-env": {"token": "[redacted]"}}'
		);

		const paren = sanitizeDiagnosticText('password=(hunter2)');
		expect(paren).toBe('password=([redacted])');
		expect(paren).not.toContain('hunter2');

		const withPunctuation = sanitizeDiagnosticText(
			'password=(hunter2), status=ok; token="secret-value"; retry=yes'
		);
		expect(withPunctuation).toContain('password=([redacted]), status=ok');
		expect(withPunctuation).toContain('token="[redacted]"; retry=yes');
		expect(withPunctuation).not.toContain('hunter2');
		expect(withPunctuation).not.toContain('secret-value');

		const cli = sanitizeDiagnosticText('request failed --password=(hunter2) --token "secret"');
		expect(cli).toBe('request failed --password=([redacted]) --token "[redacted]"');
		expect(cli).not.toContain('hunter2');
		expect(cli).not.toContain('"secret"');
		expect(cli).toContain('request failed');
	});

	it('redacts sensitive keys after prefixes, separators, newlines, and quoted string text', () => {
		const cases: Array<[string, string, string]> = [
			['error: password=hunter2', 'hunter2', 'error: password=[redacted]'],
			['login failed: password=secret', 'secret=', 'login failed: password=[redacted]'],
			['config:\n  password: hunter2', 'hunter2', 'config:\n  password: [redacted]'],
			['cause=secret=abc', 'abc', 'cause=secret=[redacted]'],
			[
				'{"msg":"failed: password=hunter2"}',
				'hunter2',
				'{"msg":"failed: password=[redacted]"}'
			]
		];
		for (const [input, leaked, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain(leaked);
			expect(cleaned).toBe(expected);
		}
	});

	it('redacts quoted sensitive keys with spaces and CLI flags inside structured strings', () => {
		expect(sanitizeDiagnosticText('{"client secret":"abc"}')).toBe('{"client secret":"[redacted]"}');
		expect(sanitizeDiagnosticText('{"api key":"abc"}')).toBe('{"api key":"[redacted]"}');
		expect(sanitizeDiagnosticText('{"command":"--token=abc --password=def"}')).toBe(
			'{"command":"--token=[redacted] --password=[redacted]"}'
		);
		expect(sanitizeDiagnosticText('"--token=abc"')).toBe('"--token=[redacted]"');
	});

	it('preserves quotes, wrappers, adjacent params, and line boundaries while redacting values', () => {
		expect(sanitizeDiagnosticText('{"error":"password=hunter2"}')).toBe(
			'{"error":"password=[redacted]"}'
		);
		expect(sanitizeDiagnosticText('message="invalid token: abc"')).toBe(
			'message="invalid token: [redacted]"'
		);
		expect(sanitizeDiagnosticText('token=abc&foo=bar')).toBe('token=[redacted]&foo=bar');
		expect(sanitizeDiagnosticText('password:\nnext line')).toBe('password:\nnext line');
		expect(sanitizeDiagnosticText('secret:\nfoo=bar')).toBe('secret:\nfoo=bar');
	});

	it('preserves uppercase diagnostic fields instead of treating them as env dumps', () => {
		const uppercaseDiagnostics = 'CODE: ECONNREFUSED\nSTATUS: 503\nRETRY: yes';
		expect(sanitizeDiagnosticText(uppercaseDiagnostics)).toBe(uppercaseDiagnostics);
		expect(sanitizeDiagnosticText('STATUS: Failed')).toBe('STATUS: Failed');

		const lowercaseDiagnostics = 'request failed\ncode=ECONNREFUSED\nstatus=503\nretry=yes\nnext line stays';
		expect(sanitizeDiagnosticText(lowercaseDiagnostics)).toBe(lowercaseDiagnostics);
		expect(sanitizeDiagnosticText('path=/v1/tasks failed 404')).toBe('path=/v1/tasks failed 404');
		expect(sanitizeDiagnosticText('my-env: {a: b}')).toBe('my-env: {a: b}');

		const envAssignments = sanitizeDiagnosticText('PATH=/usr/bin HOME=/root');
		expect(envAssignments).not.toContain('/usr/bin');
		expect(envAssignments).not.toContain('/root');
	});

	it('redacts backtick/malformed wrappers and fails closed on multiline quoted credential values', () => {
		expect(sanitizeDiagnosticText('password=`secret` status=ok')).toBe(
			'password=`[redacted]` status=ok'
		);
		expect(sanitizeDiagnosticText('password=(a"b) status=ok')).toBe(
			'password=([redacted]) status=ok'
		);
		for (const input of [
			'password="abc\nsecret" status=ok',
			'password="abc\nsecret"\nstatus=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('secret');
		}
	});
	it('redacts camelCase and compound credential CLI flags while preserving non-sensitive command-like text', () => {
		const flags: Array<[string, string, string]> = [
			['run --apiKey=abc', '--apiKey=abc', 'run --apiKey=[redacted]'],
			['run --clientSecret=cs', '--clientSecret=cs', 'run --clientSecret=[redacted]'],
			['run --authToken=at', '--authToken=at', 'run --authToken=[redacted]'],
			['run --sessionId=sid', '--sessionId=sid', 'run --sessionId=[redacted]'],
			['run --privateKey=pem', '--privateKey=pem', 'run --privateKey=[redacted]'],
			['run --accessKey=xyz', '--accessKey=xyz', 'run --accessKey=[redacted]'],
			['run --access-key-id=AKIA123', '--access-key-id=AKIA123', 'run --access-key-id=[redacted]'],
			['run --session-id=sid', '--session-id=sid', 'run --session-id=[redacted]'],
			[
				'{"command":"run --apiKey=abc --verbose --host example.test"}',
				'abc',
				'{"command":"run --apiKey=[redacted] --verbose --host example.test"}'
			]
		];
		for (const [input, leaked, expected] of flags) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain(leaked);
		}
		expect(sanitizeDiagnosticText('"--apiKey=abc"')).toBe('"--apiKey=[redacted]"');
		expect(sanitizeDiagnosticText('"--access-key-id=AKIA123"')).toBe(
			'"--access-key-id=[redacted]"'
		);
		expect(sanitizeDiagnosticText('tool --verbose --host example.test')).toBe(
			'tool --verbose --host example.test'
		);
	});

	it('redacts common raw environment assignments, lowercase groups, and inline comments', () => {
		const rawEnv = sanitizeDiagnosticText(
			[
				'KUBECONFIG=/root/.kube/config',
				'DOCKER_HOST=tcp://docker:2375',
				'GOPATH=/root/go',
				'AWS_REGION=us-east-1',
				'path=/usr/bin HOME=/root',
				'path=/usr/local/bin # comment',
				'http_proxy: http://proxy:3128 # comment'
			].join('\n')
		);
		expect(rawEnv).toContain('[redacted environment');
		for (const leaked of [
			'/root/.kube/config',
			'tcp://docker:2375',
			'/root/go',
			'us-east-1',
			'/usr/bin',
			'/root',
			'/usr/local/bin',
			'proxy:3128'
		]) {
			expect(rawEnv).not.toContain(leaked);
		}
	});

	it('does not consume sibling tokens or comments when a credential value is absent', () => {
		expect(sanitizeDiagnosticText('password= status=ok')).toBe('password= status=ok');
		expect(sanitizeDiagnosticText('tool --token --verbose --host x')).toBe(
			'tool --token --verbose --host x'
		);
		expect(sanitizeDiagnosticText('tool --token= --verbose --host x')).toBe(
			'tool --token= --verbose --host x'
		);
		expect(sanitizeDiagnosticText('password: # comment')).toBe('password: # comment');
		expect(sanitizeDiagnosticText('password= # comment')).toBe('password= # comment');
	});

	it('uses identifier segment boundaries and counter exclusions for non-secret diagnostics', () => {
		const counters = 'token_count=3 max_tokens=4096 status=failed';
		expect(sanitizeDiagnosticText(counters)).toBe(counters);
		expect(sanitizeDiagnosticText('tokenizer: failed')).toBe('tokenizer: failed');
	});

	it('fails closed on unterminated and diagnostic-like cross-line quoted values', () => {
		for (const input of [
			'password="abc\nstatus=ok\nretry=yes',
			'run --token "abc\nstatus=ok\nretry=yes',
			'password="abc\nfailed to parse "vm" config\nstatus=failed',
			'password="abc\nstatus=ok"'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('status=ok');
			expect(cleaned).not.toContain('failed to parse');
		}
	});
	it('redacts plural credential identifiers while preserving counter metrics and tokenizer', () => {
		expect(sanitizeDiagnosticText('tokens=abc')).toBe('tokens=[redacted]');
		expect(sanitizeDiagnosticText('access_tokens=abc status=ok')).toBe(
			'access_tokens=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('refresh_tokens=def')).toBe('refresh_tokens=[redacted]');
		expect(sanitizeDiagnosticText('api_tokens=ghi')).toBe('api_tokens=[redacted]');
		expect(
			sanitizeDiagnosticText('secrets=shh passwords=pw api_keys=key credentials=cred')
		).toBe('secrets=[redacted] passwords=[redacted] api_keys=[redacted] credentials=[redacted]');

		const counters = 'max_tokens=4096 token_count=3 tokenizer=failed max_keys=4';
		expect(sanitizeDiagnosticText(counters)).toBe(counters);
	});

	it('consumes embedded and trailing quoted or wrapped credential suffixes', () => {
		expect(sanitizeDiagnosticText('password=abc"def" status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('password=abc`def` status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('password="abc"def status=ok')).toBe(
			'password="[redacted]" status=ok'
		);
		expect(sanitizeDiagnosticText('password=(abc)def status=ok')).toBe(
			'password=([redacted]) status=ok'
		);
	});

	it('does not consume colon/CLI sibling assignments when a credential value is absent', () => {
		expect(sanitizeDiagnosticText('password= status: ok')).toBe('password= status: ok');
		expect(sanitizeDiagnosticText('password = status: ok')).toBe('password = status: ok');
		expect(sanitizeDiagnosticText('tool --token status=ok --host x')).toBe(
			'tool --token status=ok --host x'
		);
		expect(sanitizeDiagnosticText('tool --token status: ok --host x')).toBe(
			'tool --token status: ok --host x'
		);
	});

	it('preserves uppercase and key=value diagnostics instead of classifying them as env', () => {
		expect(sanitizeDiagnosticText('STATUS=Failed')).toBe('STATUS=Failed');
		expect(sanitizeDiagnosticText('CODE=ECONNREFUSED STATUS=503 RETRY=yes')).toBe(
			'CODE=ECONNREFUSED STATUS=503 RETRY=yes'
		);
		expect(sanitizeDiagnosticText('path=/v1/tasks status=404')).toBe(
			'path=/v1/tasks status=404'
		);
	});

	it('decodes JSON unicode escapes in quoted keys before sensitivity classification', () => {
		expect(sanitizeDiagnosticText('{"pass\\u0077ord":"abc"}')).toBe(
			'{"pass\\u0077ord":"[redacted]"}'
		);
		expect(sanitizeDiagnosticText('{"\\u0070assword":"abc"}')).toBe(
			'{"\\u0070assword":"[redacted]"}'
		);
		expect(sanitizeDiagnosticText('{"\\ud83d\\ude00password":"abc"}')).toBe(
			'{"\\ud83d\\ude00password":"[redacted]"}'
		);
		expect(sanitizeDiagnosticText('{"note":"keep","\\u0074oken":"abc"}')).toBe(
			'{"note":"keep","\\u0074oken":"[redacted]"}'
		);
	});

	it('redacts YAML block-scalar credential continuations while preserving siblings', () => {
		expect(sanitizeDiagnosticText('password: |\n  hunter2\nstatus: ok')).toBe(
			'password: [redacted]\nstatus: ok'
		);
		expect(sanitizeDiagnosticText('password: >-\n  hunter2\nstatus: ok')).toBe(
			'password: [redacted]\nstatus: ok'
		);
		const nested = sanitizeDiagnosticText(
			'config:\n  password: |+\n    hunter2\n    secret2\n  status: ok\nnext: keep'
		);
		expect(nested).not.toContain('hunter2');
		expect(nested).not.toContain('secret2');
		expect(nested).toContain('status: ok');
		expect(nested).toContain('next: keep');
	});

	it('keeps credentials containing separators redacted while preserving genuine spaced/quoted siblings', () => {
		expect(sanitizeDiagnosticText('password = admin:hunter2')).toBe('password = [redacted]');
		expect(sanitizeDiagnosticText('password = dXNlcjpwYXNz==')).toBe('password = [redacted]');
		expect(sanitizeDiagnosticText('password = abc=def')).toBe('password = [redacted]');
		expect(sanitizeDiagnosticText('tool --token admin:hunter2 --host x')).toBe(
			'tool --token [redacted] --host x'
		);
		expect(sanitizeDiagnosticText('tool --token dXNlcjpwYXNz== --host x')).toBe(
			'tool --token [redacted] --host x'
		);
		expect(sanitizeDiagnosticText('password= status : ok')).toBe('password= status : ok');
		expect(sanitizeDiagnosticText('password = "status": "ok"')).toBe(
			'password = "status": "ok"'
		);
	});

	it('consumes embedded quoted/backtick segments containing spaces and separators', () => {
		const cases: Array<[string, string]> = [
			['password=abc"def ghi" status=ok', 'password=[redacted] status=ok'],
			["password=abc'def ghi' status=ok", 'password=[redacted] status=ok'],
			['password=abc`def ghi` status=ok', 'password=[redacted] status=ok'],
			['password=abc"def,ghi" status=ok', 'password=[redacted] status=ok'],
			['password=abc"def&ghi" status=ok', 'password=[redacted] status=ok'],
			['password=abc" def" status=ok', 'password=[redacted] status=ok']
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('def');
			expect(cleaned).not.toContain('ghi');
		}
	});

	it('redacts YAML block-scalar list items and anchored/tagged headers using key-column indentation', () => {
		expect(sanitizeDiagnosticText('- password: |\n    hunter2\n  status: ok\n- next: keep')).toBe(
			'- password: [redacted]\n  status: ok\n- next: keep'
		);
		const indentedList = sanitizeDiagnosticText(
			'  - password: >-\n      hunter2\n    status: ok\n  - next: keep'
		);
		expect(indentedList).not.toContain('hunter2');
		expect(indentedList).toContain('status: ok');
		expect(indentedList).toContain('  - next: keep');
		expect(indentedList).toContain('password: [redacted]');
		expect(sanitizeDiagnosticText('password: &pw |\n  hunter2\nstatus: ok')).toBe(
			'password: [redacted]\nstatus: ok'
		);
		expect(sanitizeDiagnosticText('password: !!str |\n  hunter2\nstatus: ok')).toBe(
			'password: [redacted]\nstatus: ok'
		);
	});

	it('redacts mixed env/diagnostic lines and diagnostic-looking env names while preserving request diagnostics', () => {
		for (const [input, leaked] of [
			['PATH=/usr/bin status=ok', '/usr/bin'],
			['KUBECONFIG=/root/.kube/config status=ok', '/root/.kube/config'],
			['HOME=/root code=0 status=ok', '/root'],
			['PATH_TO_STATUS_FILE=/tmp/status', '/tmp/status'],
			['STATUS_PATH=/tmp/status', '/tmp/status']
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain(leaked);
		}

		for (const diagnostic of [
			'path=/v1/tasks method=GET host=example.test',
			'path=/v1/tasks request_id=abc123',
			'path=/v1/tasks level=error',
			'LEVEL=ERROR HOST=example.test'
		]) {
			expect(sanitizeDiagnosticText(diagnostic)).toBe(diagnostic);
		}
	});

	it('preserves generic plural key/token metrics while redacting credential-qualified plurals', () => {
		for (const preserved of [
			'public_keys=3 status=ok',
			'foreign_keys=3 status=ok',
			'hot_keys=ctrl status=ok',
			'prompt_tokens=120 completion_tokens=45 status=ok',
			'tokens_used=200 status=ok',
			'input_tokens=5 output_tokens=10 status=ok',
			'max_api_keys=3',
			'count_api_keys=3',
			'api_keys_max=3'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}

		expect(sanitizeDiagnosticText('api_keys=key access_keys=key')).toBe(
			'api_keys=[redacted] access_keys=[redacted]'
		);
		expect(sanitizeDiagnosticText('secret_keys=key private_keys=key')).toBe(
			'secret_keys=[redacted] private_keys=[redacted]'
		);
	});

	it('fails closed on cross-line quoted continuations that look like assignments, flags, or contain extra quotes', () => {
		for (const input of [
			'password="abc\ns3cr3t:part" status=ok',
			'password="abc\ns3cr3t=part" status=ok',
			'password="abc\n--s3cr3t" status=ok',
			'password="abc\nsec"ret" status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('s3cr3t');
			expect(cleaned).not.toContain('sec');
		}
	});
	it('decodes unicode escapes in single-quoted keys and YAML block-scalar headers', () => {
		const quotedKey = sanitizeDiagnosticText("{'pass\\u0077ord':'abc'}");
		expect(quotedKey).toBe("{'pass\\u0077ord':'[redacted]'}");
		expect(quotedKey).not.toContain('abc');
		expect(sanitizeDiagnosticText('"\\u0070assword": |\n  hunter2\nstatus: ok')).toBe(
			'"\\u0070assword": [redacted]\nstatus: ok'
		);
		expect(sanitizeDiagnosticText("'pass\\u0077ord': >-\n  hunter2\nstatus: ok")).toBe(
			"'pass\\u0077ord': [redacted]\nstatus: ok"
		);
	});

	it('never lets generic counter/metric qualifiers exempt singular credentials', () => {
		const redactions: Array<[string, string]> = [
			['input_password=hunter2 status=ok', 'input_password=[redacted] status=ok'],
			['password_input=hunter2 status=ok', 'password_input=[redacted] status=ok'],
			['input_api_key=AKIA123 status=ok', 'input_api_key=[redacted] status=ok'],
			['api_key_input=AKIA123 status=ok', 'api_key_input=[redacted] status=ok'],
			['input_token=abc123 status=ok', 'input_token=[redacted] status=ok'],
			['output_token=abc123 status=ok', 'output_token=[redacted] status=ok'],
			['avg_password=hunter2 status=ok', 'avg_password=[redacted] status=ok'],
			['rate_secret=shh status=ok', 'rate_secret=[redacted] status=ok'],
			['metric_secret=shh status=ok', 'metric_secret=[redacted] status=ok']
		];
		for (const [input, expected] of redactions) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
		for (const preserved of [
			'prompt_tokens=120 status=ok',
			'completion_tokens=45 status=ok',
			'input_tokens=5 status=ok',
			'output_tokens=10 status=ok',
			'tokens_used=200 status=ok',
			'max_api_keys=3',
			'count_api_keys=3',
			'api_keys_max=3'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('preserves common logfmt diagnostic fields instead of treating them as env dumps', () => {
		for (const preserved of [
			'DURATION_MS=123',
			'ERROR_TYPE=timeout',
			'HTTP_STATUS=500',
			'path=/v1/tasks http_status=500',
			'path=/v1/tasks duration_ms=12',
			'path=/v1/tasks error_type=timeout',
			'path=/v1/tasks task_id=abc123',
			'path=/v1/tasks trace_id=abc',
			'path=/v1/tasks msg=hello',
			'user=alice status=ok',
			'hostname=node-1 status=ok',
			'user=alice path=/v1/tasks'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const [input, leaked] of [
			['KUBECONFIG=/root/.kube/config', '/root/.kube/config'],
			['DOCKER_HOST=unix:///var/run/docker.sock', '/var/run/docker.sock'],
			['GOPATH=/root/go', '/root/go'],
			['AWS_REGION=eu-west-1', 'eu-west-1'],
			['HOME=/root', '/root'],
			['PATH=/usr/bin', '/usr/bin'],
			['http_proxy=http://proxy.local:8080', 'proxy.local']
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain(leaked);
		}
	});

	it('recognizes logfmt diagnostic siblings for absent and cross-line values', () => {
		expect(sanitizeDiagnosticText('password= task_id=123')).toBe('password= task_id=123');
		expect(sanitizeDiagnosticText('password= msg=hello')).toBe('password= msg=hello');
		expect(sanitizeDiagnosticText('password= error_type=timeout')).toBe(
			'password= error_type=timeout'
		);
		expect(sanitizeDiagnosticText('tool --token task_id=123 --host x')).toBe(
			'tool --token task_id=123 --host x'
		);
		for (const input of [
			'password="abc\nerror_type="timeout"\nstatus=failed',
			'password="abc\nhttp_status=500"\nstatus=failed'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('http_status');
			expect(cleaned).not.toContain('error_type');
		}
	});
	it('redacts single-line unmatched embedded quote/backtick suffixes and fails closed across lines', () => {
		const cases: Array<[string, string]> = [
			['password=abc"def ghi status=ok', 'password=[redacted] status=ok'],
			['password=abc" def ghi status=ok', 'password=[redacted] status=ok'],
			["password=abc'def ghi status=ok", 'password=[redacted] status=ok'],
			["password=abc' def ghi status=ok", 'password=[redacted] status=ok'],
			['password=abc`def ghi status=ok', 'password=[redacted] status=ok'],
			['password=abc` def ghi status=ok', 'password=[redacted] status=ok'],
			['password=abc"def\nsecret" status=ok', '[redacted environment dump]'],
			["password=abc'def\nsecret' status=ok", '[redacted environment dump]'],
			['password=abc`def\nsecret` status=ok', '[redacted environment dump]']
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('def');
			expect(cleaned).not.toContain('ghi');
			expect(cleaned).not.toContain('secret');
		}
	});
	it('fails closed on diagnostic prose with quoted terms in unterminated quoted values', () => {
		for (const input of [
			'password="abc\nfailed to parse "vm" status=ok',
			"password='abc\nfailed to parse 'vm' status=ok",
			'password=`abc\nfailed to parse `vm` status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('failed to parse');
		}
	});
	it('classifies lowercase path env assignments using filesystem vs request-route evidence', () => {
		expect(sanitizeDiagnosticText('path=/usr/bin status=ok')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('path=/usr/bin code=0')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('path=/v1/tasks status=404')).toBe(
			'path=/v1/tasks status=404'
		);
	});

	it('fails closed on multi-word cross-line quoted continuations', () => {
		for (const input of [
			'password="abc\ncorrect horse battery staple" status=ok',
			'password="abc\nsecret part" status=ok',
			'password="abc\n  secret part" status=ok',
			"password='abc\ncorrect horse battery staple' status=ok",
			"password='abc\nsecret part' status=ok",
			'password=`abc\ncorrect horse battery staple` status=ok',
			'password=`abc\nsecret part` status=ok',
			'password="abc\nfailed to parse "vm" status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('secret');
			expect(cleaned).not.toContain('staple');
		}
	});
	it('redacts entire Authorization header values regardless of scheme or parameters', () => {
		expect(sanitizeDiagnosticText('Authorization: Token abc123')).toBe('Authorization: [redacted]');
		expect(
			sanitizeDiagnosticText('Authorization: Digest username="u", response="secret"')
		).toBe('Authorization: [redacted]');
		expect(sanitizeDiagnosticText('Authorization: Bearer abc:def')).toBe(
			'Authorization: [redacted]'
		);
		expect(
			sanitizeDiagnosticText('Authorization: Digest username="u", response="secret"\nstatus=ok')
		).toBe('Authorization: [redacted]\nstatus=ok');
		expect(sanitizeDiagnosticText('authorization: Token abc123')).toBe(
			'authorization: [redacted]'
		);
	});

	it('redacts YAML block-scalar keys preceded by tags or anchors', () => {
		expect(sanitizeDiagnosticText('!!str "password": |\n  hunter2\nstatus: ok')).toBe(
			'!!str "password": [redacted]\nstatus: ok'
		);
		expect(sanitizeDiagnosticText('&pw password: |\n  hunter2\nstatus: ok')).toBe(
			'&pw password: [redacted]\nstatus: ok'
		);
		const both = sanitizeDiagnosticText('&pw !!str password: >-\n  hunter2\nstatus: ok');
		expect(both).not.toContain('hunter2');
		expect(both).toContain('status: ok');
	});

	it('preserves request/path/log diagnostics while keeping required env redactions', () => {
		for (const preserved of [
			'REQUEST_PATH=/v1/tasks',
			'request_path=/v1/tasks',
			'route_path=/v1/tasks',
			'path_length=12 status=ok',
			'PATH_LENGTH=12',
			'PATH_STATUS=200',
			'AWS_REQUEST_ID=abc-123 status=ok',
			'CHV_TASK_ID=task-1 status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const [input, leaked] of [
			['PATH=/usr/bin', '/usr/bin'],
			['HOME=/root', '/root'],
			['KUBECONFIG=/root/.kube/config', '/root/.kube/config'],
			['DOCKER_HOST=unix:///var/run/docker.sock', '/var/run/docker.sock'],
			['GOPATH=/root/go', '/root/go'],
			['AWS_REGION=eu-west-1', 'eu-west-1'],
			['http_proxy=http://proxy.local:8080', 'proxy.local'],
			['PATH_TO_STATUS_FILE=/tmp/status', '/tmp/status'],
			['STATUS_PATH=/tmp/status', '/tmp/status']
		]) {
			expect(sanitizeDiagnosticText(input)).not.toContain(leaked);
		}
	});

	it('distinguishes filesystem paths from request routes for lowercase path assignments', () => {
		for (const input of [
			'path=/data/secret status=ok',
			'path=/app/config status=ok',
			'path=/workspace/data status=ok',
			'path=/data/secret'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/data');
			expect(cleaned).not.toContain('/app');
			expect(cleaned).not.toContain('/workspace');
		}
		expect(sanitizeDiagnosticText('path: /data/secret\nstatus: ok')).toBe(
			'[redacted environment entry]\nstatus: ok'
		);
		expect(sanitizeDiagnosticText('path=/v1/tasks status=404')).toBe(
			'path=/v1/tasks status=404'
		);
		expect(sanitizeDiagnosticText('path=/api/v1/tasks status=404')).toBe(
			'path=/api/v1/tasks status=404'
		);
	});

	it('preserves whitespace before flags and redacts suffix after unmatched embedded delimiters', () => {
		expect(sanitizeDiagnosticText('password=abc"def --status=ok')).toBe(
			'password=[redacted] --status=ok'
		);
		expect(sanitizeDiagnosticText('password=abc"def   --verbose')).toBe(
			'password=[redacted]   --verbose'
		);
		const parenSuffix = sanitizeDiagnosticText('password=abc"def)ghi status=ok');
		expect(parenSuffix).toBe('password=[redacted] status=ok');
		expect(parenSuffix).not.toContain('ghi');
		const bracketSuffix = sanitizeDiagnosticText('password=abc"def]ghi status=ok');
		expect(bracketSuffix).toBe('password=[redacted] status=ok');
		expect(bracketSuffix).not.toContain('ghi');
		expect(sanitizeDiagnosticText("password=abc'def --status=ok")).toBe(
			"password=[redacted] --status=ok"
		);
		expect(sanitizeDiagnosticText('password=abc`def --status=ok')).toBe(
			'password=[redacted] --status=ok'
		);
	});

	it('redacts bare indexed sensitive keys while preserving key structure', () => {
		expect(sanitizeDiagnosticText('password[0]=secret status=ok')).toBe(
			'password[0]=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('passwords[0]=secret status=ok')).toBe(
			'passwords[0]=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('password[0] = secret status=ok')).toBe(
			'password[0] = [redacted] status=ok'
		);
	});

	it('redacts whole Authorization values for equals/colon and quoted-prefix forms', () => {
		expect(sanitizeDiagnosticText('Authorization=Token abc123')).toBe(
			'Authorization=[redacted]'
		);
		expect(sanitizeDiagnosticText('Authorization = Token abc123')).toBe(
			'Authorization = [redacted]'
		);
		expect(sanitizeDiagnosticText('Proxy-Authorization=Token abc123')).toBe(
			'Proxy-Authorization=[redacted]'
		);
		expect(sanitizeDiagnosticText('http_authorization=Token abc123 status=ok')).toBe(
			'http_authorization=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('Authorization: "Token" abc123')).toBe(
			'Authorization: [redacted]'
		);
		expect(sanitizeDiagnosticText('Authorization: "Token" abc123 status=ok')).toBe(
			'Authorization: [redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('http_authorization=Token abc123\nstatus=ok')).toBe(
			'http_authorization=[redacted]\nstatus=ok'
		);
	});

	it('classifies request routes and filesystem paths using context rather than a route allowlist', () => {
		for (const preserved of [
			'path=/tasks/123 status=404',
			'path=/login status=401',
			'path=/users/42 status=200',
			'path=/oauth/token status=400',
			'path=/actuator/health status=200',
			'path=/swagger-ui/index.html status=200',
			'path=/assets/app.js status=200',
			'path=/ws/events status=101',
			'path=/ status=200',
			'path: /tasks/123\nstatus: 404'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'path=/api/secrets/file status=ok',
			'path=/v1/secrets/file status=ok',
			'path=/metrics/data/file status=ok',
			'path=/api/secrets/file'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/api');
			expect(cleaned).not.toContain('/v1');
			expect(cleaned).not.toContain('/metrics');
		}
		expect(sanitizeDiagnosticText('path: /api/secrets/file\nstatus=ok')).toBe(
			'[redacted environment entry]\nstatus=ok'
		);
	});

	it('fails closed on cross-line quoted credentials with interior matching quotes and spaces', () => {
		for (const input of [
			'password="abc\nsecret with "quote" inside" status=ok',
			"password='abc\nsecret with 'quote' inside' status=ok",
			'password=`abc\nsecret with `quote` inside` status=ok',
			'password="abc\nfailed to parse "vm" status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('secret');
			expect(cleaned).not.toContain('quote');
			expect(cleaned).not.toContain('inside');
		}
	});
	it('preserves separators and diagnostic siblings after unmatched embedded quotes', () => {
		const cases: Array<[string, string]> = [
			['password=abc"def&status=ok', 'password=[redacted]&status=ok'],
			['password=abc"def,status=ok', 'password=[redacted],status=ok'],
			['password=abc"def;status=ok', 'password=[redacted];status=ok'],
			['password=abc"def)status=ok', 'password=[redacted])status=ok'],
			['password=abc"def]status=ok', 'password=[redacted]]status=ok'],
			['password=abc"def)ghi status=ok', 'password=[redacted] status=ok'],
			['password=abc"def]ghi status=ok', 'password=[redacted] status=ok']
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('supports general bracket indexes on bare keys and CLI flags', () => {
		expect(sanitizeDiagnosticText('password[]=secret status=ok')).toBe(
			'password[]=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('passwords[]=secret status=ok')).toBe(
			'passwords[]=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('password[type]=secret status=ok')).toBe(
			'password[type]=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('tool --password[0]=secret --host x')).toBe(
			'tool --password[0]=[redacted] --host x'
		);
		expect(sanitizeDiagnosticText('tool --password[]=secret --host x')).toBe(
			'tool --password[]=[redacted] --host x'
		);
	});

	it('keeps env-style path variable suffixes redacted', () => {
		for (const input of [
			'REQUEST_PATH_FILE=/tmp/secret',
			'URL_PATH_ROOT=/tmp/secret',
			'HTTP_PATH_CACHE=/tmp/secret',
			'ENDPOINT_PATH=/tmp/secret',
			'ROUTE_PATH_TMP=/tmp/secret'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/tmp/secret');
		}
	});

	it('redacts full non-authorization credential header values while preserving following siblings', () => {
		const cases: Array<[string, string]> = [
			['Cookie: sessionid=abc; csrftoken=xyz', 'Cookie: [redacted]'],
			['Cookie: a=1, b=2', 'Cookie: [redacted]'],
			['Cookie: sessionid=abc; csrftoken=xyz status=ok', 'Cookie: [redacted] status=ok'],
			['Cookie: a=1, b=2\nstatus=ok', 'Cookie: [redacted]\nstatus=ok'],
			['Set-Cookie: session=abc; Path=/; HttpOnly status=ok', 'Set-Cookie: [redacted] status=ok'],
			['X-Auth-Token: Token abc123', 'X-Auth-Token: [redacted]'],
			['X-Auth-Token: Token abc123 status=ok', 'X-Auth-Token: [redacted] status=ok'],
			['X-Api-Key: key1, key2', 'X-Api-Key: [redacted]'],
			['X-Api-Key: key1, key2 status=ok', 'X-Api-Key: [redacted] status=ok'],
			['X-Api-Key: key1;key2 status=ok', 'X-Api-Key: [redacted] status=ok'],
			['X-Access-Token: abc def status=ok', 'X-Access-Token: [redacted] status=ok'],
			['X-Secret: abc, def status=ok', 'X-Secret: [redacted] status=ok'],
			['Api-Key: key1, key2 status=ok', 'Api-Key: [redacted] status=ok'],
			['Auth-Token: token1, token2 status=ok', 'Auth-Token: [redacted] status=ok'],
			['Access-Token: token1;token2 status=ok', 'Access-Token: [redacted] status=ok'],
			['Client-Secret: a, b status=ok', 'Client-Secret: [redacted] status=ok'],
			['Cookie: a=1;status=ok', 'Cookie: [redacted];status=ok'],
			['Cookie: a=1,status=ok', 'Cookie: [redacted],status=ok'],
			[
				'Cookie: sessionid=abc; csrftoken=xyz; status=ok',
				'Cookie: [redacted]; status=ok'
			],
			['Cookie: a=1; status=active; token=xyz status=ok', 'Cookie: [redacted] status=ok']
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('fails closed on cross-line quoted credentials with balanced interior quote pairs', () => {
		for (const input of [
			"password='abc\nit is user's secret' status=ok",
			'password="abc\nsecret with "quote" pair\nmore secret" status=ok',
			'password="abc\nfoo "bar"\nbaz" status=ok',
			"password=`abc\nit is user's secret` status=ok",
			'password=`abc\nfoo `bar`\nbaz` status=ok',
			"password='abc\nfoo 'bar'\nbaz' status=ok",
			'password="abc\nfirst "one"\nsecond "two"\nmore secret" status=ok',
			'password="abc\nfailed to parse "vm" status=ok',
			"password='abc\nfailed to parse 'vm' status=ok",
			'password=`abc\nfailed to parse `vm` status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('secret');
		}
	});
	it('handles authorization plurals, folded headers, punctuation seams, braces, and diagnostic-looking params', () => {
		const cases: Array<[string, string]> = [
			['Authorizations: Token abc123 status=ok', 'Authorizations: [redacted] status=ok'],
			['authorizations: Bearer abc123 status=ok', 'authorizations: [redacted] status=ok'],
			['Authorizations=Token abc,def status=ok', 'Authorizations=[redacted] status=ok'],
			[
				'Proxy-Authorizations: Token abc,def status=ok',
				'Proxy-Authorizations: [redacted] status=ok'
			],
			['http_authorizations=Token abc123 status=ok', 'http_authorizations=[redacted] status=ok'],
			['Authorization: Token abc}def status=ok', 'Authorization: [redacted] status=ok'],
			['Authorization: Token abc}def,status=ok', 'Authorization: [redacted],status=ok'],
			['Authorization: Token abc}def;status=ok', 'Authorization: [redacted];status=ok'],
			['Authorization: Digest status=401, response="secret"', 'Authorization: [redacted]'],
			['Authorization: Digest method=GET, response="secret"', 'Authorization: [redacted]'],
			[
				'Authorization: Digest host=example.test, response="secret"',
				'Authorization: [redacted]'
			],
			['Authorization: Digest id=1, response="secret"', 'Authorization: [redacted]'],
			['Authorization: status=401, response="secret"', 'Authorization: [redacted]'],
			[
				'Authorization: Digest username="u", response="secret"\nstatus=ok',
				'Authorization: [redacted]\nstatus=ok'
			],
			['Authorization: Token abc,status=ok', 'Authorization: [redacted],status=ok'],
			['Authorization: Token abc;status=ok', 'Authorization: [redacted];status=ok'],
			[
				'Authorization: Token abc,response="secret",status=ok',
				'Authorization: [redacted],status=ok'
			],
			[
				'Authorization: Token abc;response="secret";status=ok',
				'Authorization: [redacted];status=ok'
			]
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
		for (const punctuation of [',', ';', ')', ']', '}']) {
			const input = `Authorization: "Token"${punctuation} response="secret" status=ok`;
			expect(sanitizeDiagnosticText(input)).toBe('Authorization: [redacted] status=ok');
		}
		for (const folded of [
			'Authorization:\n  Token abc123\nstatus=ok',
			'Authorization:\n  Token abc123\n  more secret\nstatus=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(folded);
			expect(cleaned).toContain('[redacted]');
			expect(cleaned).toContain('status=ok');
			expect(cleaned).not.toContain('Token');
			expect(cleaned).not.toContain('abc123');
			expect(cleaned).not.toContain('more secret');
		}
	});

	it('preserves request routes and redacts filesystem paths under unlisted roots', () => {
		for (const preserved of [
			'path=/tasks/123 status=ok',
			'path=/tasks/123 status=failed',
			'path: /tasks/123\nstatus: ok',
			'path=/login',
			'path=/api/v1/config status=404',
			'path=/api/v1/files status=200',
			'path=/api/v1/data status=404'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const [input, leaked] of [
			['path=/app/customer-list status=404', '/app/customer-list'],
			['path=/deployments/current status=200', '/deployments/current'],
			['path=/keys/prod status=200', '/keys/prod'],
			['path=/certs/ca status=200', '/certs/ca'],
			['path=/app/customer-list', '/app/customer-list']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toContain('[redacted environment');
			expect(cleaned).not.toContain(leaked);
		}
		expect(sanitizeDiagnosticText('path: /app/customer-list\nstatus: ok')).toBe(
			'[redacted environment entry]\nstatus: ok'
		);
	});

	it('redacts path-like environment variable variants and standard environment variables', () => {
		for (const [input, leaked] of [
			['REQUEST_PATH_FILE_ID=/tmp/secret', '/tmp/secret'],
			['PATH_TO_STATUS_FILE_ID=/tmp/secret', '/tmp/secret'],
			['ENDPOINT_PATH_TYPE=/tmp/secret', '/tmp/secret'],
			['STATUS_PATH_CODE=/tmp/secret', '/tmp/secret'],
			['AWS_REQUEST_PATH=/tmp/secret', '/tmp/secret'],
			['CHV_REQUEST_PATH=/tmp/secret', '/tmp/secret'],
			['PYTHONPATH=/opt/venv/lib/python3.11/site-packages', '/opt/venv'],
			['MANPATH=/usr/local/share/man', '/usr/local/share/man'],
			['SSH_AUTH_SOCK=/tmp/ssh.sock', '/tmp/ssh.sock'],
			['XDG_CONFIG_HOME=/home/user/.config', '/home/user/.config'],
			['XDG_CACHE_HOME=/home/user/.cache', '/home/user/.cache'],
			['SSL_CERT_FILE=/etc/ssl/certs/ca.pem', '/etc/ssl/certs'],
			['GIT_INDEX_FILE=/tmp/index', '/tmp/index'],
			['NODE_PATH=/opt/node/lib/node_modules', '/opt/node'],
			['CLASSPATH=/opt/java/classes', '/opt/java'],
			['REQUESTS_CA_BUNDLE=/etc/ca.pem', '/etc/ca.pem'],
			['SSL_CERT_DIR=/etc/ssl/certs', '/etc/ssl/certs'],
			['XDG_DATA_HOME=/home/user/.local/share', '/home/user/.local/share'],
			['pythonpath=/opt/venv/lib', '/opt/venv/lib']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain(leaked);
		}
	});

	it('redacts YAML block-scalar environment dumps while preserving following siblings', () => {
		const cases: Array<[string, string[]]> = [
			['env: |\n  PATH=/usr/bin\n  HOME=/root\nstatus: ok', ['PATH=', 'HOME=', '/usr/bin']],
			['env: >\n  PATH=/usr/bin\n  HOME=/root\nstatus: ok', ['PATH=', 'HOME=', '/root']],
			['env: |-\n  PATH=/usr/bin\nstatus: ok', ['PATH=', '/usr/bin']],
			[
				'env: |+\n  PATH=/usr/bin\n\n  HOME=/root\nstatus: ok',
				['PATH=', 'HOME=', '/usr/bin', '/root']
			],
			['environment: >\n  PATH=/usr/bin\n  HOME=/root\nstatus: ok', ['PATH=', 'HOME=']],
			['  env: |\n    PATH=/usr/bin\n  status: ok', ['PATH=', '/usr/bin']],
			['- env: |\n    PATH=/usr/bin\n- status: ok', ['PATH=', '/usr/bin']],
			['env: |\nPATH=/usr/bin\nHOME=/root\nstatus: ok', ['PATH=', 'HOME=', '/usr/bin']]
		];
		for (const [input, forbidden] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toContain('[redacted environment');
			expect(cleaned).toContain('status: ok');
			for (const token of forbidden) {
				expect(cleaned).not.toContain(token);
			}
		}
	});

	it('redacts quoted bracket indexes, quoted-key prefixes, and dotted CLI flags', () => {
		const cases: Array<[string, string]> = [
			[
				'password["a]b"]=secret status=ok',
				'password["a]b"]=[redacted] status=ok'
			],
			[
				"password['a]b']=secret status=ok",
				"password['a]b']=[redacted] status=ok"
			],
			['"password"[0]=secret status=ok', '"password"[0]=[redacted] status=ok'],
			["'password'[0]=secret status=ok", "'password'[0]=[redacted] status=ok"],
			[
				'"password"["a]b"]=secret status=ok',
				'"password"["a]b"]=[redacted] status=ok'
			],
			[
				'password["a]b"][0]=secret status=ok',
				'password["a]b"][0]=[redacted] status=ok'
			],
			['tool --password["a]b"]=secret --host x', 'tool --password["a]b"]=[redacted] --host x'],
			['tool --password["a]b"] secret --host x', 'tool --password["a]b"] [redacted] --host x'],
			["tool --password['a]b']=secret --host x", "tool --password['a]b']=[redacted] --host x"],
			['tool --password.0=secret --host x', 'tool --password.0=[redacted] --host x'],
			['tool --password.0 secret --host x', 'tool --password.0 [redacted] --host x'],
			['password.0=secret status=ok', 'password.0=[redacted] status=ok']
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('applies whole-value header redaction to quoted credential-header keys', () => {
		const cases: Array<[string, string]> = [
			['"Authorization": Token abc123 status=ok', '"Authorization": [redacted] status=ok'],
			["'Authorization': Token abc123 status=ok", "'Authorization': [redacted] status=ok"],
			[
				'"Authorization": "Digest username=\\"u\\", response=\\"secret\\""',
				'"Authorization": "[redacted]"'
			],
			['"Cookie": sessionid=abc; csrftoken=xyz status=ok', '"Cookie": [redacted] status=ok'],
			[
				"'Set-Cookie': session=abc; Path=/; HttpOnly status=ok",
				"'Set-Cookie': [redacted] status=ok"
			],
			[
				'"X-Auth-Token": Token abc123 status=ok',
				'"X-Auth-Token": [redacted] status=ok'
			],
			[
				'{"Authorization": "Bearer token-secret", "status": "ok"}',
				'{"Authorization": "[redacted]", "status": "ok"}'
			]
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('redacts plain and plural credential headers and bare keys as whole values', () => {
		const cases: Array<[string, string]> = [
			['Credential: user:pass extra status=ok', 'Credential: [redacted] status=ok'],
			['Password: abc def status=ok', 'Password: [redacted] status=ok'],
			['password: abc def status=ok', 'password: [redacted] status=ok'],
			['X-Credentials: a, b status=ok', 'X-Credentials: [redacted] status=ok'],
			['Api-Keys: key1, key2 status=ok', 'Api-Keys: [redacted] status=ok'],
			['X-Keys: key1, key2 status=ok', 'X-Keys: [redacted] status=ok'],
			['credentials: a, b status=ok', 'credentials: [redacted] status=ok'],
			['passwords: a, b status=ok', 'passwords: [redacted] status=ok'],
			['api-key: a, b status=ok', 'api-key: [redacted] status=ok'],
			['api-keys: a, b status=ok', 'api-keys: [redacted] status=ok'],
			['x-keys: a, b status=ok', 'x-keys: [redacted] status=ok'],
			['credential=abc def status=ok', 'credential=[redacted] status=ok'],
			['password=abc def status=ok', 'password=[redacted] status=ok'],
			['secret=abc def status=ok', 'secret=[redacted] status=ok'],
			['token=abc def status=ok', 'token=[redacted] status=ok'],
			['credentials=a,b status=ok', 'credentials=[redacted] status=ok'],
			['X-Credentials=a,b status=ok', 'X-Credentials=[redacted] status=ok'],
			['Api-Keys=a,b status=ok', 'Api-Keys=[redacted] status=ok'],
			['X-Keys=a,b status=ok', 'X-Keys=[redacted] status=ok'],
			['X-Keys=a,b&status=ok', 'X-Keys=[redacted]&status=ok'],
			['max_x_keys=3', 'max_x_keys=3']
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('fails closed on cross-line quoted credentials with interior quotes and punctuation', () => {
		for (const input of [
			'password="abc\nsecret "part", inside" status=ok',
			"password='abc\nsecret 'part', inside' status=ok",
			'password=`abc\nsecret `part`, inside` status=ok',
			'password="abc\nsecret "part". inside" status=ok',
			'password="abc\nDigest username="u", response="secret", more" status=ok',
			'password="abc\nfailed to parse "vm" status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('part');
			expect(cleaned).not.toContain('inside');
			expect(cleaned).not.toContain('secret');
		}
	});
	it('redacts colon-separated CLI credential flags including indexed and dotted names', () => {
		const cases: Array<[string, string]> = [
			['tool --password:secret --host x', 'tool --password:[redacted] --host x'],
			['tool --token:abc --host x', 'tool --token:[redacted] --host x'],
			['tool --api-key:abc --host x', 'tool --api-key:[redacted] --host x'],
			['tool --password["a]b"]:secret --host x', 'tool --password["a]b"]:[redacted] --host x'],
			['tool --password.0:secret --host x', 'tool --password.0:[redacted] --host x'],
			['tool --password: secret --host x', 'tool --password: [redacted] --host x'],
			['tool --password: status=ok --host x', 'tool --password: status=ok --host x']
		];
		for (const [input, expected] of cases) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('preserves versioned/query routes while redacting unlisted-root filesystem paths', () => {
		for (const preserved of [
			'path=/api/v1/app/users status=200',
			'path=/api/v1/home status=200',
			'path=/api/v1/bin status=200',
			'path=/oauth/authorize?next=/app/home status=302',
			'path=/api/v1/config status=404',
			'path=/api/v1/files status=200',
			'path=/api/v1/data status=404'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'path=/Users/alice/customer-list status=404',
			'path=/snap/pkg/current status=200',
			'path=/nix/store/abc-secret status=200',
			'path: /snap/pkg/current\nstatus: 200'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toContain('[redacted environment');
			expect(cleaned).not.toContain('/Users');
			expect(cleaned).not.toContain('/snap');
			expect(cleaned).not.toContain('/nix');
		}
	});

	it('recognizes standard uppercase environment variables without redacting uppercase diagnostics', () => {
		for (const input of [
			'GOROOT=/usr/local/go',
			'DOTNET_ROOT=/usr/share/dotnet',
			'RBENV_ROOT=/home/u/.rbenv',
			'YARN_CACHE_FOLDER=/home/u/.cache/yarn',
			'DISPLAY=:0',
			'WAYLAND_DISPLAY=wayland-0',
			'XAUTHORITY=/home/u/.Xauthority',
			'USERPROFILE=C:\\Users\\u',
			'APPDATA=C:\\Users\\u\\AppData\\Roaming',
			'GOROOT: /usr/local/go',
			'GOROOT=/usr/local/go DOTNET_ROOT=/usr/share/dotnet'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment entry]');
		}
		for (const preserved of [
			'CODE: ECONNREFUSED\nSTATUS: 503\nRETRY: yes',
			'DURATION_MS=123 ERROR_TYPE=timeout HTTP_STATUS=500 LEVEL=error HOST=example.test',
			'STATUS=Failed'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('fails closed on multiple quoted terms on continuation lines', () => {
		for (const input of [
			'password="abc\nfoo "one" "two"\nmore secret" status=ok',
			'password="abc\nuse "quoted" "term"\nremaining secret" status=ok',
			"password='abc\nfoo 'one' 'two'\nmore secret' status=ok",
			"password='abc\nuse 'quoted' 'term'\nremaining secret' status=ok",
			'password=`abc\nfoo `one` `two`\nmore secret` status=ok',
			'password=`abc\nuse `quoted` `term`\nremaining secret` status=ok',
			'password="abc\nfoo "one"\n"two"\nmore secret" status=ok',
			'password="abc\nfoo "one" "two"\nstatus=ok',
			'password="abc\nfailed to parse "vm" status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			for (const leaked of ['more secret', 'remaining secret', 'one', 'two', 'quoted', 'term']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});
	it('consumes comma and semicolon credential suffixes for CLI flags while preserving siblings', () => {
		const cases: Array<[string, string]> = [
			['tool --password=abc,def status=ok', 'tool --password=[redacted] status=ok'],
			['tool --password:abc,def status=ok', 'tool --password:[redacted] status=ok'],
			['tool --password abc,def status=ok', 'tool --password [redacted] status=ok'],
			['tool --password=abc;def status=ok', 'tool --password=[redacted] status=ok'],
			['tool --password:abc;def status=ok', 'tool --password:[redacted] status=ok'],
			['tool --token=abc,def --host x', 'tool --token=[redacted] --host x'],
			['tool --api-key=abc;def --host x', 'tool --api-key=[redacted] --host x'],
			['tool --password=abc,def,status=ok --host x', 'tool --password=[redacted],status=ok --host x'],
			['tool --password=abc,status=ok --host x', 'tool --password=[redacted],status=ok --host x'],
			['tool --password=abc;status=ok --host x', 'tool --password=[redacted];status=ok --host x'],
			['tool --password=abc;--host x', 'tool --password=[redacted];--host x']
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('abc');
			expect(cleaned).not.toContain('def');
		}
	});

	it('preserves ordinary uppercase diagnostics while redacting known environment variables', () => {
		for (const preserved of [
			'REGION=us-east-1 status=ok',
			'ACTION: StartVm',
			'PHASE=Ready status=ok',
			'VERSION=v1.2.3',
			'TARGET=vm-1',
			'ZONE=eu-west-1',
			'CLUSTER=prod',
			'STAGE=Apply',
			'REGION: us-east-1',
			'CODE=ECONNREFUSED STATUS=503 RETRY=yes'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'GOROOT=/usr/local/go',
			'DOTNET_ROOT=/usr/share/dotnet',
			'RBENV_ROOT=/home/u/.rbenv',
			'YARN_CACHE_FOLDER=/home/u/.cache/yarn',
			'DISPLAY=:0',
			'WAYLAND_DISPLAY=wayland-0',
			'XAUTHORITY=/home/u/.Xauthority',
			'USERPROFILE=C:\\Users\\u',
			'APPDATA=C:\\Users\\u\\AppData\\Roaming',
			'GOROOT=/usr/local/go REGION=us-east-1',
			'env:\n  REGION=us-east-1\nstatus: ok',
			'export CUSTOM_FLAG=1'
		]) {
			expect(sanitizeDiagnosticText(input)).toContain('[redacted environment');
		}
	});

	it('preserves deep lowercase request routes while redacting filesystem paths', () => {
		for (const preserved of [
			'path=/api/health/live/ready status=200',
			'path=/users/42/profile status=200',
			'path=/tasks/123/events status=200',
			'path=/vms/vm-1/snapshots status=200',
			'path: /tasks/123/events\nstatus: 200',
			'path=/api/health/live/ready'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'path=/data/secret status=ok',
			'path=/app/config status=ok',
			'path=/workspace/data status=ok',
			'path=/Users/alice/customer-list status=404',
			'path=/snap/pkg/current status=200',
			'path=/nix/store/abc-secret status=200',
			'path=/api/secrets/file status=ok',
			'path=/v1/secrets/file status=ok',
			'path=/metrics/data/file status=ok',
			'path=/usr/bin status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
		}
	});

	it('fails closed on cross-line quoted credentials with blank and whitespace-only lines', () => {
		for (const input of [
			'password="abc\nfoo "one" "two"\n\nmore secret" status=ok',
			'password="abc\nfoo "one" "two"\n   \nmore secret" status=ok',
			"password='abc\nfoo 'one' 'two'\n\nmore secret' status=ok",
			"password='abc\nfoo 'one' 'two'\n   \nmore secret' status=ok",
			'password=`abc\nfoo `one` `two`\n\nmore secret` status=ok',
			'password=`abc\nfoo `one` `two`\n   \nmore secret` status=ok',
			'password="abc\nfoo "one" "two" "three"\n\nmore secret" status=ok',
			"password='abc\nfoo 'one' 'two' 'three'\n   \nmore secret' status=ok",
			'password=`abc\nfoo `one` `two` `three`\n\nmore secret` status=ok',
			'password="abc\nfoo "one" "two"\n\nstatus=ok',
			'password="abc\nfailed to parse "vm" status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			for (const leaked of ['more secret', 'one', 'two', 'three']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});
	it('preserves API and deep routes with filesystem-like segment names', () => {
		for (const preserved of [
			'path=/api/config/settings status=200',
			'path=/api/data/export status=200',
			'path=/api/files/list status=200',
			'path=/api/logs/tail status=200',
			'path=/api/home/users status=200',
			'path=/health/live/ready status=200',
			'path=/users/alice/profile status=200',
			'path=/api/health/file status=200',
			'path: /api/config/settings\nstatus: 200'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('classifies unlisted filesystem roots with ID-like segments as env paths', () => {
		for (const input of [
			'path=/snap/pkg/node-1 status=200',
			'path=/nix/store/abc-123 status=200',
			'path=/snap/other/app_12 status=200',
			'path=/data/secret status=ok',
			'path=/app/config status=ok',
			'path=/workspace/data status=ok',
			'path=/Users/alice/customer-list status=404',
			'path=/snap/pkg/current status=200',
			'path=/nix/store/abc-secret status=200',
			'path=/api/secrets/file status=ok',
			'path=/v1/secrets/file status=ok',
			'path=/metrics/data/file status=ok',
			'path=/usr/bin status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
		}
		for (const preserved of [
			'path=/vms/vm-1/snapshots status=200',
			'path=/users/42/profile status=200',
			'path=/tasks/123/events status=200',
			'path=/users/alice/profile status=200',
			'path=/health/live/ready status=200',
			'path=/api/health/live/ready status=200',
			'path=/swagger-ui/index.html status=200',
			'path=/assets/app.js status=200'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts common shell environment variables while preserving uppercase diagnostics', () => {
		for (const input of [
			'OLDPWD=/root',
			'HISTFILE=/home/u/.bash_history',
			'UID=0',
			'PPID=1',
			'SHLVL=1',
			'HOSTTYPE=x86_64',
			'OSTYPE=linux-gnu',
			'BASH_VERSION=5.2',
			'IFS=:',
			'PS1=\\u@\\h',
			'LOGNAME=root',
			'TMP=/tmp',
			'LS_COLORS=di=1;34'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment entry]');
		}
		for (const preserved of [
			'REGION=us-east-1 status=ok',
			'ACTION: StartVm',
			'PHASE=Ready status=ok',
			'VERSION=v1.2.3',
			'TARGET=vm-1',
			'ZONE=eu-west-1',
			'CLUSTER=prod',
			'STAGE=Apply',
			'CODE: ECONNREFUSED\nSTATUS: 503\nRETRY: yes',
			'DURATION_MS=123 ERROR_TYPE=timeout HTTP_STATUS=500 LEVEL=error HOST=example.test'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('preserves lowercase diagnostic fields while keeping standard environment redactions', () => {
		for (const preserved of [
			'temp=37.5 status=ok',
			'seconds=30 status=ok',
			'lines=120 status=200',
			'groups=3 status=ok',
			'random=42 status=ok',
			'editor=vim status=ok',
			'tz=UTC status=ok',
			'temp: 37.5\nstatus: ok',
			'HISTOGRAM=foo',
			'LS_ASSET=foo',
			'LESS_THAN=1'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'OLDPWD=/root',
			'HISTFILE=/home/u/.bash_history',
			'UID=0',
			'PPID=1',
			'SHLVL=1',
			'HOSTTYPE=x86_64',
			'OSTYPE=linux-gnu',
			'BASH_VERSION=5.2',
			'IFS=:',
			'PS1=\\u@\\h',
			'LS_COLORS=di=1;34',
			'LC_ALL=C',
			'DBUS_SESSION_BUS_ADDRESS=unix:path=/run/bus'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment entry]');
		}
		for (const preserved of [
			'REGION=us-east-1 status=ok',
			'ACTION: StartVm',
			'PHASE=Ready status=ok',
			'VERSION=v1.2.3',
			'TARGET=vm-1',
			'ZONE=eu-west-1',
			'CLUSTER=prod',
			'STAGE=Apply',
			'CODE: ECONNREFUSED\nSTATUS: 503\nRETRY: yes',
			'DURATION_MS=123 ERROR_TYPE=timeout HTTP_STATUS=500 LEVEL=error HOST=example.test'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('preserves deep non-API routes and shallow routes with filesystem-like names', () => {
		for (const preserved of [
			'path=/oauth/authorize/consent status=302',
			'path=/login/mfa/verify status=200',
			'path=/auth/callback/github status=302',
			'path=/static/css/main status=200',
			'path=/packages/list status=200',
			'path=/store/items status=200',
			'path=/latest/release status=200',
			'path=/health/live/ready status=200',
			'path=/users/alice/profile status=200',
			'path: /oauth/authorize/consent\nstatus: 302'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts unlisted-root filesystem paths with ambiguous route-like segments', () => {
		for (const input of [
			'path=/snap/apps/node-1 status=200',
			'path=/snap/status/file_1 status=200',
			'path=/snap/other/items/abc-123 status=200',
			'path=/snap/pkg/current status=200',
			'path=/nix/store/abc-secret status=200',
			'path=/snap/pkg/node-1 status=200',
			'path=/nix/store/abc-123 status=200',
			'path=/data/secret status=ok',
			'path=/app/config status=ok',
			'path=/workspace/data status=ok',
			'path=/Users/alice/customer-list status=404',
			'path=/api/secrets/file status=ok',
			'path=/v1/secrets/file status=ok',
			'path=/metrics/data/file status=ok'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment entry]');
		}
	});

	it('redacts simple shell environment entries and fails closed on function syntax', () => {
		for (const input of [
			'PROMPT_COMMAND=history -a',
			'BASH_COMMAND=echo hello',
			'PS1=\\u@\\h \\w \\$',
			'PS1=\\u@\\h\\ \\w\\ \\$',
			'LESSOPEN=|lesspipe %s',
			'LESSOPEN=|/usr/bin/lesspipe.sh %s',
			'HISTTIMEFORMAT=%F %T',
			'PROMPT_COMMAND="history -a"',
			'PROMPT_COMMAND=history -a # comment',
			'PS0=\\[\\]',
			'SRANDOM=12345',
			'EPOCHSECONDS=1700000000',
			'EPOCHREALTIME=1700000000.123456',
			'ZSH_THEME=robbyrussell',
			'PYENV_ROOT=/home/u/.pyenv',
			'YARN_GLOBAL_FOLDER=/home/u/.yarn/global',
			'GOMODCACHE=/root/go/pkg/mod',
			'GOPROXY=https://proxy.golang.org,direct'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment entry]');
		}
		for (const input of [
			'BASH_FUNC_foo%%=() { echo hi; }',
			'BASH_FUNC_my-func.v2%%=() { printf "%s" "$1"; }',
			'export BASH_FUNC_foo%%=() { echo hi; }',
			'env BASH_FUNC_foo%%=() { echo hi; }',
			'environment=BASH_FUNC_foo%%=() { echo hi; }',
			'- BASH_FUNC_foo%%=() { echo hi; }'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const preserved of [
			'password= status=ok',
			'path=/v1/tasks status=404',
			'temp=37.5 status=ok',
			'seconds=30 status=ok',
			'lines=120 status=200',
			'groups=3 status=ok',
			'random=42 status=ok',
			'editor=vim status=ok',
			'tz=UTC status=ok',
			'HISTOGRAM=foo',
			'LS_ASSET=foo',
			'LESS_THAN=1',
			'user=alice status=ok',
			'hostname=node-1 status=ok',
			'user=alice path=/v1/tasks',
			'REGION=us-east-1 status=ok',
			'PHASE=Ready status=ok',
			'VERSION=v1.2.3',
			'DURATION_MS=123 ERROR_TYPE=timeout HTTP_STATUS=500 LEVEL=error HOST=example.test',
			'request failed code=ECONNREFUSED status=503 retry=yes'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts multiline shell environment values and function blocks without leaking continuations', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  echo ok;\n echo top-secret-value\n}',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ok;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() { echo "one\nsecret"\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ok;\n echo top-secret-value\n} status=ok',
				'[redacted environment dump]'
			],
			["PS1='line1\nline2'", '[redacted environment dump]'],
			["PS1='line1\nline2'\nstatus=ok", '[redacted environment dump]'],
			["PS1='line1\nline2' status=ok", '[redacted environment dump]'],
			[
				'PROMPT_COMMAND="echo one\necho two"',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND="echo one\necho two"\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND="echo one\necho two" status=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=echo one \\\n echo two\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(echo one\n echo two)\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['echo ok', 'echo one', 'echo two', 'top-secret-value', 'secret', 'line2', '}']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('redacts declare/typeset exports and option-bearing env prefixes with multiline values', () => {
		const redactions: Array<[string, string]> = [
			['declare -x HOME="/root"', '[redacted environment entry]'],
			['typeset -x HOME=/root', '[redacted environment entry]'],
			['declare -gx HOME=/root', '[redacted environment entry]'],
			['declare --export HOME=/root', '[redacted environment entry]'],
			[
				'declare -x BASH_FUNC_foo%%="() { echo ok;\n echo top-secret-value\n}"',
				'[redacted environment dump]'
			],
			[
				'declare -x BASH_FUNC_foo%%="() { echo ok;\n echo top-secret-value\n}"\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				"typeset -x BASH_FUNC_foo%%='() { echo ok;\n echo top-secret-value\n}'",
				'[redacted environment dump]'
			],
			['env -i HOME=/root', '[redacted environment entry]'],
			['env -u FOO HOME=/root', '[redacted environment entry]'],
			['env --unset FOO HOME=/root', '[redacted environment entry]'],
			['env --unset=FOO HOME=/root', '[redacted environment entry]'],
			['env -i -u FOO HOME=/root', '[redacted environment entry]'],
			['env -iu FOO HOME=/root', '[redacted environment entry]'],
			['env -i -C /tmp HOME=/root', '[redacted environment entry]'],
			['env -- HOME=/root', '[redacted environment entry]'],
			['env -u FOO HOME="/root with space"', '[redacted environment entry]'],
			[
				"env -i PS1='line1\nline2'\nstatus=ok",
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of redactions) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['/root', 'top-secret-value', 'echo ok', 'line2']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
		for (const preserved of [
			'password= status=ok',
			'path=/v1/tasks status=404',
			'REGION=us-east-1 status=ok',
			'request failed code=ECONNREFUSED status=503 retry=yes'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of ['env -i /bin/true', 'env echo top-secret-value']) {
			expect(sanitizeDiagnosticText(input)).toBe(input);
		}
	});

	it('tracks shell-aware function braces, heredocs, and late command substitutions', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  echo ok;\n echo foo}\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				"BASH_FUNC_foo%%=() {  echo ok;\ncat <<'EOF'\n}\necho top-secret-value\nEOF\n echo tail\n}\nstatus=ok",
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ok;\n echo {;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() { echo literal {\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=echo ok \\\n $(echo first\n echo top-secret-value)\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=echo ok \\\n echo mid \\\n $(echo first\n echo top-secret-value)\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['echo ok', 'echo first', 'echo foo', 'echo tail', 'top-secret-value', '}']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on unterminated shell env continuations', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND="echo one\npassword reset failed\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				"PS1='line1\nrequest failed\nstatus=ok",
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ok;\nrequest failed\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND="echo one\necho two\npassword reset failed\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('echo one');
			expect(cleaned).not.toContain('echo ok');
		}
		for (const [input, expected] of [
			[
				'PROMPT_COMMAND="echo one\nfailed to connect\necho two" status=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ok;\nrequest failed\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		] as Array<[string, string]>) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('redacts abbreviated long env options and split-string assignments', () => {
		for (const input of [
			'env --u FOO HOME=/root',
			'env --uns FOO HOME=/root',
			'env --unse FOO HOME=/root',
			'env --uns=FOO HOME=/root',
			"env -S 'HOME=/root'",
			"env --split-string='HOME=/root'",
			"env --split-string 'HOME=/root'",
			"env -S 'FOO=bar HOME=/root'",
			"env -S '-i HOME=/root'",
			"env -S '-u FOO HOME=/root'"
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/root');
		}
		for (const input of [
			"env -S 'FOO=bar /bin/true'",
			"env -S '/bin/true HOME=/root'",
			"env -S 'echo HOME=/root'",
			"env -S '-i /bin/true'"
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('/root');
		}
		expect(sanitizeDiagnosticText('env -i /bin/true')).toBe('env -i /bin/true');
		for (const preserved of [
			'password= status=ok',
			'path=/v1/tasks status=404',
			'REGION=us-east-1 status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('tracks nested quotes inside command substitutions and command blocks', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND="$(echo "one\nsecret")"\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo "$(printf \'%s\\n\' "one\n}\nsecret")";\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND="$(echo "$(echo "one\nsecret")")"\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=\'$(echo "one\nsecret")\'\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['secret', 'top-secret-value', 'echo "one', 'printf']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('distinguishes arithmetic shifts from heredocs and preserves following diagnostics', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  echo $((1 << 3));\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo $((1 << 3));\n status=0;\n echo top-secret-value\n}\nnext diagnostic line',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() { echo $(( (1 << 3) + (1 << 2) ));\n echo secret;\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				"BASH_FUNC_foo%%=() { echo $((1 << 3)); cat <<'EOF'\n}\n$(echo \"x\nsecret\")\nEOF\n echo tail\n}\nstatus=ok",
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'secret', 'echo tail', 'status=0']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('tracks case patterns within command substitutions without closing early', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$(case $x in\n foo) echo hi ;;\nesac)\n echo top-secret-value\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'declare -x PROMPT_COMMAND=$(case $x in\n foo) echo hi ;;\nesac)\n echo top-secret-value\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(case $x in\n foo) echo $(bar) ;;\n *) echo hi ;;\nesac)\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(case $x in\n foo) echo hi ;;\nesac) status=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(\ncase $x in\n foo) echo hi ;;\nesac\n)\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['foo) echo hi', 'case $x', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('supports ANSI-C quoting in multiline values and split-string parsing', () => {
		const cases: Array<[string, string]> = [
			[
				"PS1=$'it\\'s\nsecret'\nstatus=ok",
				'[redacted environment dump]'
			],
			[
				"PS1=$'foo\\\\'\nstatus=ok",
				'[redacted environment dump]'
			],
			[
				"PROMPT_COMMAND=$'echo one\npassword reset failed\nstatus=ok",
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['secret', 'echo one', '$\\']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
		for (const input of [
			"env -S $'HOME=/root'",
			"env --split-string=$'HOME=/root'",
			"env -S $'FOO=bar HOME=/root'",
			"env -S $'FOO=bar\\nHOME=/root'",
			"env $'HOME=/root'"
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/root');
		}
		for (const preserved of [
			'password= status=ok',
			'path=/v1/tasks status=404'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of ["env -S $'echo HOME=/root'", "env -S $'echo hi'"]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
	});

	it('recognizes arithmetic commands after shell reserved words and legacy arithmetic expansion', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  if (( 1 << 3 )); then\n echo ok;\n fi;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  while (( 1 << 3 )); do\n echo ok;\n done;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  until (( 1 << 3 )); do\n echo ok;\n done;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  for ((i=0; i<1; i++)); do\n echo ok;\n done;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  ! (( 1 << 3 ));\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo $[1 << 3];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['echo ok', 'top-secret-value', 'status=0', 'fi;', 'done;']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed as a whole field for closed shell structures and quotes', () => {
		const cases: Array<[string, string]> = [
			[
				"PS1='line1\nline2'\necho success\nstatus=ok",
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() { echo ok;\n}\ncat output\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() { echo ok;\n}\nif failed\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(echo hi)\necho success\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('line2');
			expect(cleaned).not.toContain('echo ok');
		}
	});

	it('redacts multiline ANSI-C assignments and decoded quoted concatenations', () => {
		const redactions: Array<[string, string]> = [
			["env $'HOME=/root\nmore'", '[redacted environment dump]'],
			["export $'HOME=/root\nmore'", '[redacted environment dump]'],
			["declare -x $'HOME=/root\nmore'", '[redacted environment dump]'],
			["declare $'HOME=/root\nmore'", '[redacted environment dump]'],
			["env -S $'HOME=/root\nmore'", '[redacted environment dump]'],
			["env $'HOME'=/root", '[redacted environment entry]'],
			["env $'\\110OME=/root'", '[redacted environment entry]'],
			["export $'\\110OME=/root'", '[redacted environment entry]'],
			["declare -x $'HOME'=/root", '[redacted environment entry]'],
			["declare $'HOME'=/root", '[redacted environment entry]'],
			["declare $'\\110OME=/root'", '[redacted environment entry]']
		];
		for (const [input, expected] of redactions) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('/root');
			expect(cleaned).not.toContain('more');
		}
		for (const preserved of ['password= status=ok', 'path=/v1/tasks status=404']) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of ["export $'echo hi'", "env $'echo HOME=/root'"]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
	});

	it('tracks case statements after reserved words inside command substitutions', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$(if true; then case x in\n foo)\nmycommand top-secret-value\n;;\nesac; fi)\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'declare -x PROMPT_COMMAND=$(if true; then case x in\n foo)\nmycommand top-secret-value\n;;\nesac; fi)\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(while true; do case x in\n foo)\nmycommand top-secret-value\n;;\nesac; done)\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(if true; then case x in\n foo) echo hi ;;\n *) echo fallback ;;\nesac; else echo no; fi)\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['foo)', 'mycommand', 'top-secret-value', 'case x', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('treats here-strings as redirections rather than heredocs', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  cat <<< "hello";\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  cat <<< hello;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  time -p cat <<< hi;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['hello', 'top-secret-value', 'status=0']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('tracks time/coproc prefixes and array subscripts as shell structure', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  time -p { echo ok; };\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  a[1<<2]=x;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  time -p (( 1 << 3 ));\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  coproc mycop { echo ok; };\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  coproc mycop (( 1 << 3 ));\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ${a[1<<2]};\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['echo ok', 'top-secret-value', 'status=0', 'a[1<<2]']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('redacts concatenated quoted keys and backslash-continued quoted assignments', () => {
		const redactions: Array<[string, string]> = [
			["env 'HOME''=/root'", '[redacted environment entry]'],
			["env 'HO''ME'=/root", '[redacted environment entry]'],
			["env 'H'\\\n'OME'=/root", '[redacted environment dump]'],
			["env $'H\\\nOME=/root'", '[redacted environment dump]'],
			["env \"HOME\"\"=/root\"", '[redacted environment entry]'],
			["env 'H'$'OME'=/root", '[redacted environment entry]'],
			["env $'H'\"OME\"=/root", '[redacted environment entry]'],
			["env $'H'\\\n'OME'=/root", '[redacted environment dump]'],
			["export 'HOME''=/root'", '[redacted environment entry]'],
			["declare -x 'HOME''=/root'", '[redacted environment entry]'],
			["declare -x $'HO''ME'=/root", '[redacted environment entry]']
		];
		for (const [input, expected] of redactions) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('/root');
		}
		for (const preserved of ['password= status=ok', 'path=/v1/tasks status=404']) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of ["export 'echo hi'", "env 'echo' 'HOME=/root'"]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
	});

	it('tracks case statements inside brace groups in command substitutions', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$( { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'declare -x PROMPT_COMMAND=$( { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$( { if true; then case x in\n foo) echo hi ;;\nesac; fi; } )\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['foo)', 'mycommand', 'top-secret-value', 'case x', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed as a whole field after closed command substitutions', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$(echo one\n echo two)\n echo success\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(echo one\n echo two)\n cat output\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(echo one\n echo two)\n if failed\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(echo hi)\n echo success\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('echo two');
		}
	});

	it('tracks array subscripts without treating literal or quoted brackets as arithmetic', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  echo [;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  if [[ $x == "]" ]]; then\n status=0;\n echo top-secret-value\n fi\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  a["x]"]=y;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				"BASH_FUNC_foo%%=() {  a['x]']=y;\n status=0;\n echo top-secret-value\n}\nstatus=ok",
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  a[x\\]=1];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() { echo a[;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', 'echo a[', 'a["x]"']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
		const unmatched = sanitizeDiagnosticText(
			'PROMPT_COMMAND=echo [\n  echo success\nstatus=ok'
		);
		expect(unmatched).toBe('[redacted environment dump]');
	});

	it('tracks function keyword definitions and nested braces as shell structure', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$(function f { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; })\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(function f() { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; })\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'declare -x PROMPT_COMMAND=$(function f { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; })\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  function inner { echo ok; };\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  function inner() { case x in\n foo) echo ok ;;\nesac; };\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(function f { case x in\n foo) echo hi ;;\nesac; }; echo done)\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['function f', 'function inner', 'mycommand', 'top-secret-value', 'case x', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('decodes locale-translated double-quoted shell words in env assignments', () => {
		const redactions: Array<[string, string]> = [
			['env $"HOME"=/root', '[redacted environment entry]'],
			['export $"HOME"=/root', '[redacted environment entry]'],
			['declare -x $"HOME"=/root', '[redacted environment entry]'],
			['declare $"HOME"=/root', '[redacted environment entry]'],
			['$"HOME"=/root', '[redacted environment entry]'],
			['env -S $"HOME=/root"', '[redacted environment entry]'],
			['env -S $"FOO=bar HOME=/root"', '[redacted environment entry]'],
			['H$"OME"=/root', '[redacted environment entry]'],
			['env $"HO"$"ME"=/root', '[redacted environment entry]'],
			['$"H"\'OME\'=/root', '[redacted environment entry]'],
			["$'H'$\"OME\"=/root", '[redacted environment entry]']
		];
		for (const [input, expected] of redactions) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('/root');
		}
		for (const preserved of ['password= status=ok', 'path=/v1/tasks status=404']) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('$"echo hi"')).toBe('$"echo hi"');
		expect(sanitizeDiagnosticText('env -S $"echo HOME=/root"')).toBe(
			'[redacted environment dump]'
		);
	});

	it('tracks braces with shell context in arrays, parameter expansions, and case patterns', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  arr=(});\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo $(arr=(}));\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  arr=([0]=x "{ }");\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ${x:-\n};\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  case x in\n { ) echo ok ;;\nesac\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', 'arr=(', 'echo ok', '${x:-']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
		const parameterContinuation = sanitizeDiagnosticText(
			'HOME=${x:-\nsecret-value\n}\nstatus=ok'
		);
		expect(parameterContinuation).toBe('[redacted environment dump]');
		expect(parameterContinuation).not.toContain('secret-value');
		const nestedParameterContinuation = sanitizeDiagnosticText(
			'HOME=${x:-$(echo secret\n)}\n  echo success\nstatus=ok'
		);
		expect(nestedParameterContinuation).toBe(
			'[redacted environment dump]'
		);
		expect(nestedParameterContinuation).not.toContain('secret');
	});

	it('parses nested shell constructs when checking array subscript containment', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  echo a[$(echo ]);\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  x=a[$(echo ]);\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo a[$(echo ]) ];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo a[$((1 << 2))];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo a[$[1 << 2]];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo a[${x:-]}];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', 'echo a[']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
		const nonFunction = sanitizeDiagnosticText(
			'HOME=a[$(echo ])\n  echo success\nstatus=ok'
		);
		expect(nonFunction).toBe('[redacted environment dump]');
	});

	it('accepts punctuation-ending function names after the function keyword', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$(function f- { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(function f. { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(function f+ { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'declare -x PROMPT_COMMAND=$(function f- { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$(function f-() { case x in\n foo)\nmycommand top-secret-value\n;;\nesac; } )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  function f+ { echo ok; };\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  function f-() { case x in\n foo) echo ok ;;\nesac; };\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['mycommand', 'top-secret-value', 'function f', 'case x', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on process substitutions in functions and parameter expansions', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  echo <(true) };\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo <(true) {\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ${x:-<(echo })};\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo >(true) };\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ${x:->(echo })};\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo <(echo >(echo })) };\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  arr=(<(echo }));\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', 'echo <(', 'echo >(']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on multiline array subscripts across lines', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  a[\n} ];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  x=a[\n} ]=y;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  a[\n$(echo ])\n];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  a[\n${x:-]}\n];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  a[$([[\n} == z\n]])];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ${a[\n} ]};\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', 'a[', '} ]']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on conditional command contexts without leaking braces or operators', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  [[ x == y && } == z ]];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  [[ x == y || { == z ]];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  [[ x == y && ( } == z ) ]];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  [[ ! ( { == z || } == y ) ]];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  [[ x == y &&\n } == z ]];\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  if [[ x == y && } == z ]]; then\n status=0;\n echo top-secret-value\n fi\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$( [[ x == } && ( { == z ) ]]\n echo top-secret-value )\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', '[[', '} == z', '{ == z']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on optional leading parentheses in case patterns inside command substitutions', () => {
		const cases: Array<[string, string]> = [
			[
				'PROMPT_COMMAND=$(case x in (foo)\n status=0\n echo top-secret-value\n;;\nesac)\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'PROMPT_COMMAND=$( (case x in (foo)\n status=0\n echo top-secret-value\n;;\nesac) )\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'declare -x PROMPT_COMMAND=$(case x in (foo)\n echo top-secret-value\n;;\nesac)\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', '(foo)', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on extglob patterns without leaking internal shell syntax', () => {
		const cases: Array<[string, string]> = [
			[
				'BASH_FUNC_foo%%=() {  case x in \n @(a) | {)\n echo ok\n ;;\n esac;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo @(foo|});\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  case x in\n !(a|})\n echo ok\n ;;\n esac;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  case x in\n +(a|})\n echo ok\n ;;\n esac;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  case x in\n ?(a|})\n echo ok\n ;;\n esac;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  case x in\n *(a|})\n echo ok\n ;;\n esac;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo @(a|@(b|})) ;\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo @(")"|});\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			],
			[
				'BASH_FUNC_foo%%=() {  echo ${x:-@(a|})};\n status=0;\n echo top-secret-value\n}\nstatus=ok',
				'[redacted environment dump]'
			]
		];
		for (const [input, expected] of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			for (const leaked of ['top-secret-value', 'status=0', 'echo ok', 'case x', 'esac']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed on ambiguous or unclosed shell env dumps without affecting diagnostics', () => {
		const ambiguous: string[] = [
			'BASH_FUNC_foo%%=() {  echo $(echo hi\nstatus=0\necho top-secret-value',
			'BASH_FUNC_foo%%=() {  echo <(echo hi\nstatus=0\necho top-secret-value',
			'BASH_FUNC_foo%%=() {  echo ${x:-\nstatus=0\necho top-secret-value',
			'BASH_FUNC_foo%%=() {  echo $((1 << 3\nstatus=0\necho top-secret-value',
			'BASH_FUNC_foo%%=() {  echo @(foo\nstatus=0\necho top-secret-value',
			'BASH_FUNC_foo%%=() {  echo ok\nstatus=0\necho top-secret-value'
		];
		for (const input of ambiguous) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('status=0');
		}
		for (const diagnostic of [
			'request failed code=ECONNREFUSED status=503 retry=yes',
			'operation failed\nstatus=503\nerror: timeout',
			'PROMPT_COMMAND=$(echo hi)\nstatus=ok',
			'BASH_FUNC_foo%%=() {  echo ok\n}\nstatus=ok'
		]) {
			const expected =
				diagnostic === 'PROMPT_COMMAND=$(echo hi)\nstatus=ok' ||
				diagnostic === 'BASH_FUNC_foo%%=() {  echo ok\n}\nstatus=ok'
					? '[redacted environment dump]'
					: diagnostic;
			expect(sanitizeDiagnosticText(diagnostic)).toBe(expected);
		}
	});

	it('fails closed as a whole field on shell grammar edge cases', () => {
		const cases: string[] = [
			'BASH_FUNC_foo%%=() {  !(echo top-secret-value)\n status=0\n}\nstatus=ok',
			'BASH_FUNC_foo%%=() {  ! (echo top-secret-value)\n status=0\n}\nstatus=ok',
			'BASH_FUNC_foo%%=() {  echo $(! (echo top-secret-value))\n}\nstatus=ok',
			'PROMPT_COMMAND=!(echo top-secret-value)\nstatus=ok',
			'PROMPT_COMMAND=! (echo top-secret-value)\nstatus=ok',
			'foo+() {  echo top-secret-value;\n}\nstatus=ok',
			'foo!() {  echo top-secret-value;\n}\nstatus=ok',
			'foo+ () { echo top-secret-value; }\nstatus=ok',
			'function foo+ { echo top-secret-value; }\nstatus=ok',
			'function foo!() { echo top-secret-value; }\nstatus=ok',
			'BASH_FUNC_foo%%=() { echo one; }\nBASH_FUNC_bar%%=() { echo two; }\nstatus=ok',
			'BASH_FUNC_foo%%=() { echo one; }\nstatus=ok\nretry=no',
			'PROMPT_COMMAND=arr[\n} ];\n echo top-secret-value\nstatus=ok',
			'PROMPT_COMMAND=a[\nstatus=ok\n]',
			"BASH_FUNC_foo%%=() {  cat <<''\n}\necho top-secret-value\n''\n}\nstatus=ok",
			"PROMPT_COMMAND=$(cat <<''\n}\necho top-secret-value\n''\n)\nstatus=ok",
			"PROMPT_COMMAND=cat <<''\necho top-secret-value\n''\nstatus=ok"
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			for (const leaked of [
				'top-secret-value',
				'status=ok',
				'status=0',
				'echo one',
				'echo two',
				'echo top-secret-value'
			]) {
				expect(cleaned).not.toContain(leaked);
			}
		}
	});

	it('fails closed for unknown assignments, quoted heredocs, and arbitrary function definitions', () => {
		const cases = [
			'MY_VAR="line1\ntop-secret-value"\nstatus=ok',
			'MY_VAR=foo \\\ntop-secret-value\nstatus=ok',
			'MY_VAR=x"line1\ntop-secret-value"',
			"MY_VAR=x'line1\ntop-secret-value'",
			'MY_VAR=$(echo top-secret-value)\nstatus=ok',
			'MY_VAR=$(echo hi\ntop-secret-value)\nstatus=ok',
			"MY_VAR=$'line1\ntop-secret-value'\nstatus=ok",
			'MY_VAR=$"line1\ntop-secret-value"\nstatus=ok',
			'my_var="line1\ntop-secret-value"\nstatus=ok',
			'MY_VAR=(a b)\ntop-secret-value',
			'MY_VAR[a[0]]=$(echo top-secret-value)',
			'MY_VAR["a]b"]=$(echo top-secret-value)',
			"MY_VAR['a]b']=$(echo top-secret-value)",
			'MY_VAR=foo; echo top-secret-value',
			'MY_VAR=foo && echo top-secret-value',
			'MY_VAR=foo || echo top-secret-value',
			'MY_VAR=foo & echo top-secret-value',
			'MY_VAR=foo | cat',
			'MY_VAR=| echo top-secret-value',
			'MY_VAR=|echo top-secret-value',
			'MY_VAR=foo;2>/dev/null echo top-secret-value',
			'MY_VAR=${HOME:-top-secret-value}\nstatus=ok',
			'MY_VAR=<(echo top-secret-value)\nstatus=ok',
			'MY_VAR=$((1 + 2))\nstatus=ok',
			"cat <<$'EOF'\ntop-secret-value\nEOF",
			'cat <<$"EOF"\ntop-secret-value\nEOF',
			"env FOO=bar cat <<$'EOF'\ntop-secret-value\nEOF",
			'foo/bar() {\n echo top-secret-value\n}\nstatus=ok',
			'if true; then foo() {\n echo top-secret-value\n}; fi\nstatus=ok',
			'function foo/bar() {\n echo top-secret-value\n}\nstatus=ok',
			'then foo.bar-baz() {\n echo top-secret-value\n}\nstatus=ok',
			'time -p foo() {\n echo top-secret-value\n}',
			'time -p function foo {\n echo top-secret-value\n}',
			'foo() # comment\n{ echo top-secret-value; }; foo',
			'foo() \\\n{ echo top-secret-value; }; foo',
			'function foo # comment\n{ echo top-secret-value; }; foo',
			'function foo \\\n{ echo top-secret-value; }; foo',
			'foo()# comment\n{ echo top-secret-value; }; foo',
			'foo()\t# comment\n{ echo top-secret-value; }; foo',
			'foo() # comment\n( echo top-secret-value )',
			'time MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"',
			'time -p MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"',
			'! MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"',
			'if true; then MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"; fi',
			'while true; do MY_VAR="line1\ntop-secret-value"; done',
			'for x in a b; do MY_VAR="line1\ntop-secret-value"; done',
			'local MY_VAR="line1\ntop-secret-value"',
			'local MY_VAR=$(echo top-secret-value)'
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('secret');
		}
	});

	it('fails closed on unsafe or unterminated multiline credential continuations', () => {
		const cases = [
			'password="line1\nsecret"; echo top-secret-value',
			'password="line1\nsecret\nstatus=ok',
			'password="line1\nsecret\nstatus=ok"',
			'password="line1\nsecret" echo top-secret-value',
			'token="line1\nsecret"; echo top-secret-value',
			'token="line1\nsecret\nstatus=ok',
			'password[0]="line1\nsecret"; echo top-secret-value',
			'password[0]="line1\nsecret\nstatus=ok',
			'password=`line1\nsecret`; echo top-secret-value',
			'password=`line1\nsecret\nstatus=ok',
			'password=(line1\nsecret); echo top-secret-value',
			'password=(line1\nsecret)',
			'password=(line1\nsecret',
			'password=(line1\nsecret) status=ok'
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('secret');
		}
	});

	it('fails closed for diagnostic-looking and quote-balanced multiline credential continuations', () => {
		const cases = [
			'password="line1\nstatus=ok\ntop-secret-value"',
			"password=\"line1\ntop-secret 'x'\nstatus=ok",
			"password=\"line1\ndon't tell anyone's secret",
			"token='line1\nstatus=ok\ntop-secret-value'",
			'password="line1\nstatus=ok\ntop-secret-value\nend"',
			'echo ok; password="line1\nsecret"; echo top-secret-value'
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('secret');
		}
	});

	it('detects prefixed assignments after control flow, conditionals, and prefix commands', () => {
		const cases = [
			'if [ -f /etc/hosts ]; then MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"; fi',
			'if /bin/true; then MY_VAR="line1\ntop-secret-value"; fi',
			'if ! [ -f /etc/hosts ]; then MY_VAR="line1\ntop-secret-value"; fi',
			'while [[ -n x ]]; do MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"; break; done',
			'if "true"; then MY_VAR="line1\ntop-secret-value"; fi',
			'if $cmd; then MY_VAR="line1\ntop-secret-value"; fi',
			'echo ok; MY_VAR="line1\ntop-secret-value"; echo "$MY_VAR"',
			'true && MY_VAR="line1\ntop-secret-value"',
			'false || MY_VAR="line1\ntop-secret-value"',
			'sudo -u root MY_VAR="line1\ntop-secret-value"',
			'exec -a name MY_VAR="line1\ntop-secret-value"'
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
		}
	});

	it('detects paren-style function definitions with escaped-newline gaps before parentheses', () => {
		const cases = [
			'foo \\\n() { echo top-secret-value; }; foo',
			'foo \\\n()\n{ echo top-secret-value; }; foo',
			'if true; then foo \\\n() { echo top-secret-value; }; fi',
			'foo\t\\\n() { echo top-secret-value; }; foo'
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
		}
	});

	it('preserves ordinary diagnostics after broadening raw shell detection', () => {
		for (const preserved of [
			'request failed status=404',
			'path=/v1/tasks status=404',
			'path=/api/v1/tasks status=200',
			'password= status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('password=abc status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('HOME=/root')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('PATH=/usr/bin')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('LESSOPEN=|lesspipe %s')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('LS_COLORS=di=1;34')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('Authorization: Bearer top-secret')).toBe(
			'Authorization: [redacted]'
		);
		expect(sanitizeDiagnosticText('Authorization: Basic dXNlcjpwYXNz')).toBe(
			'Authorization: [redacted]'
		);
		expect(sanitizeDiagnosticText('X-Api-Key: abc123 status=ok')).toBe(
			'X-Api-Key: [redacted] status=ok'
		);
	});

	it('preserves ordinary diagnostics, simple env entries, and credential header redaction', () => {
		for (const preserved of [
			'request failed status=404',
			'path=/v1/tasks status=404',
			'path=/api/v1/tasks status=200',
			'password= status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('password=abc status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('HOME=/root')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('PROMPT_COMMAND=history -a')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('Authorization: Bearer top-secret')).toBe(
			'Authorization: [redacted]'
		);
		expect(sanitizeDiagnosticText('Authorization: Basic dXNlcjpwYXNz')).toBe(
			'Authorization: [redacted]'
		);
		expect(sanitizeDiagnosticText('X-Api-Key: abc123 status=ok')).toBe(
			'X-Api-Key: [redacted] status=ok'
		);
	});

	it('fails closed on shell function signatures followed by compound-command bodies', () => {
		const cases = [
			'foo() if true; then echo top-secret-value; fi; foo',
			'foo()\nif true; then echo top-secret-value; fi\nfoo',
			'function foo case x in x) echo top-secret-value;; esac; foo',
			'foo() while true; do echo top-secret-value; break; done; foo',
			'foo() for x in a; do echo top-secret-value; done; foo',
			'foo() until false; do echo top-secret-value; break; done; foo',
			'foo() [[ -n x ]]',
			'foo() # comment\nwhile true; do echo top-secret-value; break; done; foo',
			'foo() \\\nif true; then echo top-secret-value; fi; foo'
		];
		for (const input of cases) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('secret');
		}
	});

	it('fails closed on multiline and unterminated credential values in key, header, and JSON forms', () => {
		for (const input of [
			'password: "line1\nstatus=ok\nsecret"',
			'Authorization: "line1\nstatus=ok\nsecret"',
			'{"password": "line1\nstatus=ok\nsecret"}',
			'config:\n  password: "line1\nstatus=ok\nsecret"',
			'password="line1\nstatus=ok\nsecret"',
			"password: 'line1\nstatus=ok\nsecret'",
			'password: "line1\nstatus=ok\nsecret',
			'Authorization: Bearer "line1\nstatus=ok\nsecret"',
			'config:\n  password: "line1\nstatus=ok\nsecret',
			'run --token "line1\nstatus=ok\nsecret"',
			'password: abc\\\nstatus=ok\nsecret',
			'Authorization: Bearer abc\\\ntop-secret-value',
			'password: $(echo top-secret-value)'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('line1');
			expect(cleaned).not.toContain('status=ok');
			expect(cleaned).not.toContain('secret');
			expect(cleaned).not.toContain('top-secret-value');
		}
		expect(sanitizeDiagnosticText('password=abc status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('password: "abc" status=ok')).toBe(
			'password: "[redacted]" status=ok'
		);
		expect(sanitizeDiagnosticText('{"password": "abc"} status=ok')).toBe(
			'{"password": "[redacted]"} status=ok'
		);
		expect(sanitizeDiagnosticText('Authorization: Bearer abc123 status=ok')).toBe(
			'Authorization: [redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('password: |\n  hunter2\nstatus: ok')).toBe(
			'password: [redacted]\nstatus: ok'
		);
	});

	it('detects dangerous assignment syntax anywhere on a line after redirections and commands', () => {
		for (const input of [
			'>/tmp/out MY_VAR="line1\ntop-secret-value"',
			'2>/dev/null MY_VAR="line1\ntop-secret-value"',
			'>/tmp/out password="line1\nstatus=ok\nsecret"',
			'echo ok >/tmp/out MY_VAR="line1\ntop-secret-value"',
			'echo ok >/tmp/out MY_VAR=$(echo top-secret-value)',
			'cmd arg MY_VAR="line1\ntop-secret-value"',
			'true; >/tmp/out MY_VAR="line1\ntop-secret-value"',
			">/tmp/out MY_VAR=$'line1\ntop-secret-value'",
			'>/tmp/out MY_VAR=$"line1\ntop-secret-value"',
			'>/tmp/out MY_VAR=(a b)',
			'>/tmp/out MY_VAR=arr[',
			'>/tmp/out MY_VAR=$(echo top-secret-value)',
			'>/tmp/out MY_VAR=${HOME:-top-secret-value}',
			'>/tmp/out MY_VAR=$((1+2))',
			'>/tmp/out MY_VAR=<(echo top-secret-value)',
			'>/tmp/out MY_VAR=`echo top-secret-value`',
			'>/tmp/out MY_VAR=foo; echo top-secret-value',
			'>/tmp/out MY_VAR=foo && echo top-secret-value',
			'>/tmp/out MY_VAR=foo | cat',
			'>/tmp/out MY_VAR=foo\\\n echo top-secret-value',
			'>/tmp/out arr[0]="line1\ntop-secret-value"'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('line1');
			expect(cleaned).not.toContain('status=ok');
			expect(cleaned).not.toContain('secret');
			expect(cleaned).not.toContain('top-secret-value');
		}
		for (const preserved of [
			'request failed status=404',
			'path=/v1/tasks status=404',
			'password='
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('password=abc status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('HOME=/root')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('PATH=/usr/bin')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('LESSOPEN=|lesspipe %s')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('LS_COLORS=di=1;34')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('Cookie: sessionid=abc; csrftoken=xyz status=ok')).toBe(
			'Cookie: [redacted] status=ok'
		);
	});

	it('fails closed on dangerous shell syntax in diagnostic field values', () => {
		for (const input of [
			'status=ok; echo top-secret-value',
			'status="line1\ntop-secret-value"',
			'message=$(echo top-secret-value)',
			'error="line1\ntop-secret-value"',
			'task_id=$(echo top-secret-value)'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('line1');
			expect(cleaned).not.toContain('top-secret-value');
		}
		for (const preserved of [
			'request failed status=404',
			'path=/v1/tasks status=404',
			'message=price is $5 status=200'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('scopes known-env separator exemptions to standalone simple entries', () => {
		for (const input of [
			'true; PATH=foo;2>/dev/null echo top-secret-value',
			'true; PATH=|echo top-secret-value',
			'echo ok; PATH=|echo top-secret-value',
			'true; PWD=/tmp;2>/dev/null echo top-secret-value',
			'PATH=foo;2>/dev/null echo top-secret-value',
			'PATH=|echo top-secret-value',
			'LESSOPEN=|lesspipe %s; echo top-secret-value',
			'LS_COLORS=di=1;34; echo top-secret-value'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
		}
		for (const [input, expected] of [
			['LESSOPEN=|lesspipe %s', '[redacted environment entry]'],
			[
				'LESSOPEN=|lesspipe %s\nstatus=ok',
				'[redacted environment entry]\nstatus=ok'
			],
			['LESSOPEN=|/usr/bin/lesspipe.sh %s', '[redacted environment entry]'],
			['LS_COLORS=di=1;34', '[redacted environment entry]'],
			['LS_COLORS=di=1;34\nstatus=ok', '[redacted environment entry]\nstatus=ok']
		] as Array<[string, string]>) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('scans dangerous assignments after colon/YAML content without breaking diagnostics or credentials', () => {
		for (const input of [
			'foo: bar; MY_VAR="line1\ntop-secret-value"',
			'foo: bar; echo ok; MY_VAR=$(echo top-secret-value)'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
		}
		for (const preserved of [
			'temp: 37.5\nstatus: ok',
			'path: /oauth/authorize/consent\nstatus: 302',
			'CODE: ECONNREFUSED\nSTATUS: 503\nRETRY: yes'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('Authorization: Digest username="u", response="secret"\nstatus=ok')).toBe(
			'Authorization: [redacted]\nstatus=ok'
		);
		expect(sanitizeDiagnosticText('Cookie: sessionid=abc; csrftoken=xyz status=ok')).toBe(
			'Cookie: [redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('config:\n  password: hunter2')).toBe(
			'config:\n  password: [redacted]'
		);
	});

	it('fails closed on executable shell tails, header siblings, and blank-line YAML continuations', () => {
		for (const input of [
			'status=ok; A=1 echo top-secret-value',
			'error=oops; X=1 printf %s top-secret-value',
			'status=ok; A=1>/tmp/out echo top-secret-value',
			'status=ok; A=1</dev/null echo top-secret-value',
			'status=ok; A+=1 echo top-secret-value'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('printf');
		}

		for (const input of [
			'password: "abc" status=ok; MY_VAR="line1\ntop-secret-value"; printf %s "$MY_VAR"',
			'password: "abc" status=ok; MY_VAR="line1\ntop-secret-value"',
			'"password": "abc" status=ok; MY_VAR="line1\ntop-secret-value"',
			"'password': \"abc\" status=ok; MY_VAR=\"line1\ntop-secret-value\"",
			"'password': 'abc' status=ok; MY_VAR=\"line1\ntop-secret-value\"",
			'password: "abc" status=ok; MY_VAR=`echo top-secret-value`'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('line1');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('status=ok');
		}

		for (const input of [
			'password: "abc" status=ok; echo top-secret-value',
			'Authorization: "Bearer x" status=ok; echo `echo top-secret-value`',
			'Cookie: "a=b" status=ok; echo top-secret-value',
			'X-Api-Key: "abc" status=ok; echo top-secret-value'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('status=ok');
		}

		for (const input of [
			'password:\n\n  secret',
			'password: abc\n\n  secret\nstatus=ok',
			'Authorization: Bearer abc\n\n  secret',
			'X-Api-Key: abc\n\n  secret',
			'error: password: abc\n\n  secret'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('secret');
		}

		for (const input of [
			'foo: bar; echo top-secret-value',
			'status: ok; echo top-secret-value',
			'request failed; echo top-secret-value',
			'foo: bar | cat',
			'foo: bar && echo top-secret-value',
			'foo: bar > /tmp/out',
			'foo: bar $(echo top-secret-value)',
			'echo top-secret-value <<< ok',
			'printf %s top-secret-value <<< ok',
			'bash -c "echo top-secret-value" <<< ok',
			'# comment <<< top-secret-value',
			'message="quoted <<< top-secret-value"',
			'cat <<< "hello"',
			'tool <<< status=ok'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('cat');
		}

		for (const preserved of [
			'request failed status=404',
			'path=/v1/tasks status=404',
			'message=price is $5 status=200',
			'password='
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('password=abc status=ok')).toBe(
			'password=[redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('HOME=/root')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('PATH=/usr/bin')).toBe('[redacted environment entry]');
		expect(sanitizeDiagnosticText('LESSOPEN=|lesspipe %s')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('LS_COLORS=di=1;34')).toBe(
			'[redacted environment entry]'
		);
		expect(sanitizeDiagnosticText('Authorization: Bearer top-secret')).toBe(
			'Authorization: [redacted]'
		);
		expect(sanitizeDiagnosticText('Authorization: Token abc;status=ok')).toBe(
			'Authorization: [redacted];status=ok'
		);
		expect(sanitizeDiagnosticText('Cookie: sessionid=abc; csrftoken=xyz status=ok')).toBe(
			'Cookie: [redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('Set-Cookie: session=abc; Path=/; HttpOnly status=ok')).toBe(
			'Set-Cookie: [redacted] status=ok'
		);
		expect(sanitizeDiagnosticText('X-Api-Key: abc123 status=ok')).toBe(
			'X-Api-Key: [redacted] status=ok'
		);
		expect(
			sanitizeDiagnosticText('password=(hunter2), status=ok; token="secret-value"; retry=yes')
		).toBe('password=([redacted]), status=ok; token="[redacted]"; retry=yes');
	});

	it('preserves assignment command-like tails while failing closed on shell redirections and here-strings', () => {
		for (const preserved of [
			'status=ok echo top-secret-value',
			'status=ok printf %s top-secret-value',
			'status=ok sh -c "echo top-secret-value"',
			'foo=bar echo top-secret-value',
			'status=ok A=1 echo top-secret-value',
			'status=ok\necho top-secret-value'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('password=abc status=ok echo top-secret-value')).toBe(
			'password=[redacted] status=ok echo top-secret-value'
		);
		for (const input of [
			'echo top-secret-value >- /tmp/out',
			'echo top-secret-value >= /tmp/out',
			'echo top-secret-value -> /tmp/out',
			'cat top-secret-value <- /tmp/in',
			'echo top-secret-value <= /tmp/in',
			'status=ok >- /tmp/out',
			'status=ok >= /tmp/out',
			'status=ok -> /tmp/out',
			'status=ok <- /tmp/in',
			'status=ok <= /tmp/in',
			'foo=bar >- /tmp/out',
			'cat <<< "hello"',
			'tool <<< status=ok',
			'echo top-secret-value <<< ok',
			'printf %s top-secret-value <<< ok',
			'bash -c "echo top-secret-value" <<< ok',
			'# comment <<< top-secret-value',
			'message="quoted <<< top-secret-value"'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			for (const leaked of ['top-secret-value', 'printf', 'echo', '/tmp/out', '/tmp/in']) {
				expect(cleaned).not.toContain(leaked);
			}
		}
		for (const preserved of [
			'request failed status=404',
			'path=/v1/tasks status=404',
			'path=/v1/tasks failed 404',
			'message=price is $5 status=200',
			'password=',
			'password= status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('password=abc')).toBe('password=[redacted]');
		expect(sanitizeDiagnosticText('Authorization: Bearer top-secret')).toBe(
			'Authorization: [redacted]'
		);
		for (const [input, expected] of [
			['HOME=/root', '[redacted environment entry]'],
			['PATH=/usr/bin', '[redacted environment entry]'],
			['LESSOPEN=|lesspipe %s', '[redacted environment entry]'],
			['LS_COLORS=di=1;34', '[redacted environment entry]']
		] as Array<[string, string]>) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('fails closed on here-strings while preserving env command invocations and pure env assignments', () => {
		for (const input of [
			'cat <<< "hello"',
			'tool <<< status=ok',
			'echo top-secret-value <<< ok',
			'bash -c "echo top-secret-value" <<< ok',
			'# comment <<< top-secret-value',
			'message="quoted <<< top-secret-value"'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
		}
		for (const preserved of [
			'env echo top-secret-value',
			'env printf %s top-secret-value',
			'env sh -c "echo top-secret-value"',
			'env -u HOME echo top-secret-value',
			'env --chdir=/tmp echo top-secret-value',
			'env /bin/echo top-secret-value',
			'env "echo" top-secret-value',
			'env e\\cho top-secret-value',
			"env $'echo' top-secret-value",
			'env -- echo top-secret-value',
			'env -- printf %s top-secret-value',
			'env -- sh -c "echo top-secret-value"',
			'env -- /bin/echo top-secret-value',
			'env --unset=HOME -- echo top-secret-value'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			"env -S 'echo top-secret-value'",
			"env 'echo' 'HOME=/root'",
			"env $'echo HOME=/root'"
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('/root');
		}
		expect(sanitizeDiagnosticText('env PATH=/usr/bin HOME=/root')).toBe(
			'[redacted environment entry]'
		);
	});

	it('preserves single-line command-like prose, wrappers, paths, slash prose, and command-like JSON keys', () => {
		for (const preserved of [
			'echo diagnostic value',
			'echo top-secret-value',
			'cat /var/log/example.log',
			'cat top-secret-value',
			'env -- echo diagnostic value',
			'env echo diagnostic value',
			'env -i /bin/true',
			'my_wrapper echo diagnostic value',
			'my_wrapper user echo top-secret-value',
			'my:tool echo diagnostic value',
			'ionice echo diagnostic value',
			'time time echo diagnostic value',
			'relative/path/tool diagnostic value',
			'usr/bin/echo top-secret-value',
			'relative/dir/mytool top-secret-value',
			'input/output error',
			'api/v1/tasks failed',
			'request/response mismatch',
			'message=see https://example.test/api',
			'message=see api/v1/tasks failed',
			'status=ok request/response',
			'status= echo diagnostic value',
			'status=ok echo diagnostic value',
			'status=ok printf %s top-secret-value',
			'foo=bar echo diagnostic value',
			'status= env',
			'status= cat top-secret-value',
			'head failed',
			'head data',
			'head secretvalue',
			'tail line missing',
			'yes',
			'sleep interrupted',
			'timeout waiting for host',
			'write failed',
			'command failed',
			'more info needed',
			'job_runner read file failed',
			'node_exporter failed to read file',
			'message=see node_exporter failed to read file',
			'{"echo":"top-secret-value"}',
			'{"cat":"data"}',
			'{"command":"start"}',
			'{"command":"run --verbose --host example.test"}',
			'{"price":"$5","note":"ok"}',
			'{\n  "echo" : "top-secret-value"\n}',
			'{\n  "cat" : "data"\n}',
			'{\n  "My+Tool" : "top-secret-value"\n}',
			'{\n  "Echo" : "top-secret-value"\n}',
			'{\n  "config": {\n    "echo": "top-secret-value"\n  }\n}',
			'{\n  "items": [{"cat": "data"}]\n}',
			'{\n  "key": "value"\n}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('fails closed on bare env and shell environment builtins while keeping assignment forms', () => {
		for (const input of [
			'env',
			'env # comment',
			'env --',
			'env -0',
			'env -u FOO',
			'env --unset=HOME',
			'set',
			'set -e',
			'set -o pipefail',
			'export',
			'export -p',
			'declare',
			'declare -x',
			'typeset',
			'readonly',
			'declare -p FOO',
			'typeset -p FOO',
			'readonly -p',
			'export FOO'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const input of [
			'env PATH=/usr/bin',
			'export CUSTOM_FLAG=1',
			'declare -x HOME=/root',
			'typeset -x HOME=/root',
			'readonly HOME=/root',
			'set CUSTOM_FLAG=1'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/root');
			expect(cleaned).not.toContain('/usr/bin');
		}
	});

	it('preserves environment builtins only for assignment entries or diagnostic status prose', () => {
		for (const preserved of [
			'set failed',
			'set error',
			'set pending',
			'set completed',
			'export failed',
			'export ready',
			'declare failed',
			'typeset failed',
			'readonly failed',
			'status=ok set failed',
			'status=ok export failed'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of ['set data', 'export data', 'declare data', 'set failed extra', 'set -e']) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
	});

	it('preserves plain reserved-word diagnostics while failing closed on shell constructs', () => {
		for (const preserved of [
			'for example',
			'function failed',
			'if failed',
			'while failed',
			'status=ok for example',
			'status=ok function failed'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'if true; then echo top-secret-value; fi',
			'while true; do echo top-secret-value; done',
			'for x in a; do echo top-secret-value; done',
			'function foo {\n echo top-secret-value\n}',
			'function foo # comment\n{ echo top-secret-value; }; foo'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
		}
	});

	it('fails closed on valid JSON containing shell substitution syntax while preserving benign JSON', () => {
		for (const input of [
			'{"key":"$(cat data)"}',
			'{"key":"$(cat data >&2)"}',
			'{\n  "key": "$(cat data >&2)"\n}',
			'{\n  "echo" : "$SECRET"\n}',
			'{"key":"`echo top-secret-value`"}',
			'{"key":"${HOME}"}',
			'{"key":"${SECRET}"}',
			'{"key":"$SECRET"}',
			'{"key":"$[foo]"}',
			'{"key":"$((1+1))"}',
			'{"key":"$PATH"}',
			'{"key":"<(echo top-secret-value)"}',
			'{"key":">(echo top-secret-value)"}',
			'{"key":"a\\n`echo top-secret-value`"}'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('top-secret-value');
			expect(cleaned).not.toContain('cat data');
		}
		for (const preserved of [
			'{"key": "value"}',
			'{ "key": "value" }',
			'{\n  "key": "value"\n}',
			'{"price":"$5","note":"ok"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('fails closed on path-qualified, wrapped, and deferred env and printenv invocations', () => {
		for (const input of [
			'/usr/bin/env',
			'/bin/env',
			'/usr/bin/env -0',
			'command env',
			'builtin env',
			'exec env',
			'sudo env',
			'sudo -u root env',
			'printenv',
			'printenv PATH',
			'/usr/bin/printenv',
			'command printenv',
			'command export -p',
			'builtin set',
			'builtin export',
			'builtin declare -p',
			'exec export',
			'FOO=bar env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		const multiline = sanitizeDiagnosticText('context\n/usr/bin/env\nmore');
		expect(multiline).toBe('[redacted environment dump]');
		expect(multiline).not.toContain('/usr/bin/env');
		for (const input of [
			'env PATH=/usr/bin',
			'/usr/bin/env PATH=/usr/bin',
			'command env PATH=/usr/bin'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment entry]');
			expect(cleaned).not.toContain('/usr/bin');
		}
		for (const preserved of [
			'env -- echo diagnostic value',
			'env echo diagnostic value',
			'env -i /bin/true',
			'command env echo diagnostic value',
			'status= env'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts bearer and basic credentials with flexible separators and trailing tokens', () => {
		for (const [input, expected] of [
			['bearer = hunter2', 'bearer [redacted]'],
			['basic = hunter2', 'basic [redacted]'],
			['Bearer: hunter2', 'Bearer [redacted]'],
			['Basic: dXNlcjpwYXNz', 'Basic [redacted]'],
			['Bearer abcdef hunter2', 'Bearer [redacted]'],
			['Authorization: Bearer abc123 status=ok', 'Authorization: [redacted] status=ok'],
			['Bearer: hunter2 status=ok', 'Bearer [redacted] status=ok']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
			expect(cleaned).not.toContain('dXNlcjpwYXNz');
		}
	});

	it('redacts pass, passphrase, apikey, auth, database URL, and connection string keys', () => {
		for (const [input, expected] of [
			['pass = hunter2', 'pass = [redacted]'],
			['passphrase = hunter2', 'passphrase = [redacted]'],
			['apikey = hunter2', 'apikey = [redacted]'],
			['DATABASE_URL = hunter2', 'DATABASE_URL = [redacted]'],
			['connectionString = hunter2', 'connectionString = [redacted]'],
			['{"passphrase":"hunter2"}', '{"passphrase":"[redacted]"}'],
			['{"apikey":"hunter2"}', '{"apikey":"[redacted]"}'],
			['pass: hunter2', 'pass: [redacted]'],
			['DATABASE_URL=hunter2', 'DATABASE_URL=[redacted]'],
			['connection_string: hunter2', 'connection_string: [redacted]'],
			['api_key=hunter2', 'api_key=[redacted]'],
			['auth = hunter2', 'auth = [redacted]'],
			['{"auth":"hunter2"}', '{"auth":"[redacted]"}']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
		}
		expect(sanitizeDiagnosticText('password= status=ok')).toBe('password= status=ok');
		expect(sanitizeDiagnosticText('status=ok path=/api/v1')).toBe('status=ok path=/api/v1');
	});

	it('redacts empty-username and at-sign-containing URL credentials without leaving password tails', () => {
		for (const [input, expected] of [
			['postgres://:hunter2@host/db', 'postgres://[redacted]@host/db'],
			['redis://:hunter2@host:6379', 'redis://[redacted]@host:6379'],
			['https://:hunter2@host/path', 'https://[redacted]@host/path'],
			['https://user:p@ss@host/path', 'https://[redacted]@host/path']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
			expect(cleaned).not.toContain('p@ss');
		}
		expect(sanitizeDiagnosticText('https://example.test/path')).toBe('https://example.test/path');
		expect(sanitizeDiagnosticText('postgres://host/db')).toBe('postgres://host/db');
	});

	it('redacts complete PGP private-key blocks and unterminated private-key blocks', () => {
		const pgp = sanitizeDiagnosticText(
			'-----BEGIN PGP PRIVATE KEY BLOCK-----\nSECRETPGP\n-----END PGP PRIVATE KEY BLOCK-----'
		);
		expect(pgp).toBe('[redacted private key]');
		expect(pgp).not.toContain('SECRETPGP');
		const unterminated = sanitizeDiagnosticText('-----BEGIN RSA PRIVATE KEY-----\nABC');
		expect(unterminated).toBe('[redacted private key]');
		expect(unterminated).not.toContain('ABC');
		const complete = sanitizeDiagnosticText(
			'-----BEGIN RSA PRIVATE KEY-----\nABC\n-----END RSA PRIVATE KEY-----'
		);
		expect(complete).toBe('[redacted private key]');
	});

	it('redacts bearer and basic credentials separated from values by newlines', () => {
		for (const [input, expected] of [
			['Bearer\nhunter2', 'Bearer [redacted]'],
			['Basic\nabc123', 'Basic [redacted]'],
			['bearer\n\nhunter2', 'bearer [redacted]'],
			['Authorization: Bearer\nhunter2', 'Authorization: [redacted]'],
			['Proxy-Authorization: Bearer\nhunter2', 'Proxy-Authorization: [redacted]'],
			['Authorization: Basic\ndXNlcjpwYXNz', 'Authorization: [redacted]']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
			expect(cleaned).not.toContain('abc123');
			expect(cleaned).not.toContain('dXNlcjpwYXNz');
		}
	});

	it('fails closed on nested env and printenv wrapper chains and wrapper options', () => {
		for (const input of [
			'env env',
			'env -i env',
			'env /usr/bin/env',
			'env -- /usr/bin/env',
			'env command env',
			'env sudo env',
			'env command printenv',
			'env sudo printenv',
			'timeout 5 env',
			'nice env',
			'nohup env',
			'doas env',
			'busybox env',
			'timeout 5 printenv',
			'nice printenv',
			'timeout -s KILL 5 env',
			'timeout --signal=KILL 5 env',
			'timeout -k 1 5 env',
			'nice -n 10 env',
			'nice --adjustment=5 env',
			'doas -u root env',
			'nohup -- env',
			'busybox -- env',
			'env timeout 5 env',
			'env nice printenv',
			'env env PATH=/usr/bin',
			'command -p env',
			'command -- env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const preserved of [
			'env -- echo diagnostic value',
			'env echo diagnostic value',
			'env -i /bin/true',
			'timeout 5 echo diagnostic value',
			'nice echo diagnostic value'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('preserves relative slash prose and command query forms while keeping absolute dumps closed', () => {
		for (const preserved of [
			'data/export top-secret-value',
			'logs/set data',
			'relative/dir/set data',
			'api/v1/env status=ok',
			'user/printenv error',
			'relative/set PATH=/usr/bin',
			'data/export FOO=bar',
			'command -v env',
			'command -v set',
			'command -V printenv'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of ['/usr/bin/env', '/bin/env', '/usr/bin/printenv', 'command env', 'command printenv']) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
	});

	it('preserves pass and auth metrics and non-credential values while redacting credential strings', () => {
		for (const preserved of [
			'auth_status=failed',
			'auth_mode=oauth',
			'auth_count=5',
			'pass_rate=95',
			'pass_count=5',
			'max_pass=100',
			'auth: failed status=ok',
			'{"auth_status":"failed"}',
			'{"auth_mode":"oauth"}',
			'{"pass_rate":95}',
			'{"auth":null}',
			'{"auth":true}',
			'{"auth":123}',
			'{"auth":"failed"}',
			'pass = failed',
			'pass= status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const [input, expected] of [
			['pass = hunter2', 'pass = [redacted]'],
			['passphrase = hunter2', 'passphrase = [redacted]'],
			['apikey = hunter2', 'apikey = [redacted]'],
			['auth = hunter2', 'auth = [redacted]'],
			['DATABASE_URL = hunter2', 'DATABASE_URL = [redacted]'],
			['connectionString = hunter2', 'connectionString = [redacted]'],
			['{"passphrase":"hunter2"}', '{"passphrase":"[redacted]"}'],
			['{"apikey":"hunter2"}', '{"apikey":"[redacted]"}'],
			['{"password":"hunter2"}', '{"password":"[redacted]"}'],
			['{"api_key":"hunter2"}', '{"api_key":"[redacted]"}'],
			['{"auth":"hunter2"}', '{"auth":"[redacted]"}']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
		}
	});

	it('preserves plain bearer and basic scheme prose while redacting opaque credentials', () => {
		for (const preserved of [
			'basic check failed',
			'Basic authentication failed',
			'Bearer token expired',
			'basic connectivity check failed',
			'BASIC CHECK FAILED',
			'Bearer AUTHENTICATION FAILED'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('Bearer abcde')).toBe('Bearer [redacted]');
		const trailing = sanitizeDiagnosticText('Bearer abcdef hunter2');
		expect(trailing).toBe('Bearer [redacted]');
		expect(trailing).not.toContain('abcdef');
		expect(trailing).not.toContain('hunter2');
		expect(sanitizeDiagnosticText('bearer = hunter2')).toBe('bearer [redacted]');
		expect(sanitizeDiagnosticText('Bearer: hunter2')).toBe('Bearer [redacted]');
	});

	it('redacts PGP secret-key blocks and AGE secret-key armor, complete or unterminated', () => {
		for (const input of [
			'-----BEGIN PGP SECRET KEY BLOCK-----\nSECRETPGP\n-----END PGP SECRET KEY BLOCK-----',
			'-----BEGIN PGP SECRET KEY BLOCK-----\nSECRETPGP',
			'-----BEGIN AGE SECRET KEY-----\nAGEKEY\n-----END AGE SECRET KEY-----',
			'-----BEGIN AGE SECRET KEY-----\nAGEKEY'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted private key]');
			expect(cleaned).not.toContain('SECRETPGP');
			expect(cleaned).not.toContain('AGEKEY');
		}
	});

	it('redacts compound pass/auth credential keys while preserving metric and status keys', () => {
		for (const input of [
			'user_pass=hunter2',
			'user_pass = hunter2',
			'db_pass=hunter2',
			'DB_PASS=hunter2',
			'userPass=hunter2',
			'basic_auth=hunter2',
			'basicAuth=hunter2',
			'basic_auth = hunter2',
			'proxy_auth = hunter2',
			'auth_code=hunter2',
			'authCode=hunter2',
			'auth_hash=hunter2',
			'authHash=hunter2',
			'pass_word=hunter2',
			'pass_hash=hunter2',
			'{"user_pass":"hunter2"}',
			'{"basicAuth":"hunter2"}',
			'{"auth_code":"hunter2"}',
			'{"DB_PASS":"hunter2"}',
			'--user-pass hunter2',
			'--db-pass hunter2',
			'--basic-auth hunter2',
			'--auth-code hunter2',
			'--proxy-auth hunter2'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toContain('[redacted]');
			expect(cleaned).not.toContain('hunter2');
		}
		for (const preserved of [
			'auth_status=failed',
			'auth_mode=oauth',
			'auth_count=5',
			'pass_rate=95',
			'pass_count=5',
			'max_pass=100',
			'{"auth_status":"failed"}',
			'{"auth_mode":"oauth"}',
			'{"pass_rate":95}',
			'auth_enabled=false',
			'pass_score=100'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts opaque bearer/basic tokens while strictly preserving diagnostic prose nouns', () => {
		for (const input of [
			'Bearer abcdef failed',
			'Bearer ABCDEF failed',
			'Bearer Abcdef expired',
			'Bearer abc-def failed',
			'Bearer alpha error',
			'Bearer\nabcdef failed',
			'Bearer failed',
			'Basic failed'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toMatch(/^(?:Bearer|Basic) \[redacted\]$/);
			expect(cleaned).not.toMatch(/abcdef|ABCDEF|Abcdef|abc-def|alpha|failed|expired|error/i);
		}
		for (const preserved of [
			'basic info',
			'basic information',
			'basic details',
			'Basic setup',
			'Basic info',
			'Bearer info',
			'basic check failed',
			'Basic authentication failed',
			'Bearer token expired',
			'basic connectivity check failed',
			'BASIC CHECK FAILED',
			'Bearer AUTHENTICATION FAILED'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('bearer = hunter2')).toBe('bearer [redacted]');
		expect(sanitizeDiagnosticText('Authorization: Bearer\nhunter2')).toBe('Authorization: [redacted]');
		expect(sanitizeDiagnosticText('Bearer\nhunter2')).toBe('Bearer [redacted]');
		expect(sanitizeDiagnosticText('Bearer abcdef hunter2')).toBe('Bearer [redacted]');
	});

	it('fails closed on relative executable env/printenv paths and extended wrapper chains', () => {
		for (const input of [
			'./env',
			'./printenv',
			'../bin/env',
			'bin/env',
			'sbin/env',
			'env ./env',
			'env ./printenv',
			'env ../bin/env',
			'env relative/env',
			'time env',
			'time -p env',
			'time /usr/bin/env',
			'ionice env',
			'ionice -c 3 env',
			'stdbuf -o0 env',
			'stdbuf --output=0 env',
			'setsid env',
			'setsid -f env',
			'taskset 1 env',
			'taskset -c 0 env',
			'taskset --cpu-list 0 env',
			'chroot / env',
			'chroot --userspec=root / env',
			'flock /tmp/lock env',
			'flock -w 5 /tmp/lock env',
			'flock -c env',
			'chrt 1 env',
			'chrt -f 1 env',
			'unbuffer env',
			'watch env',
			'watch -n 1 env',
			'su -c env',
			'su --command=env',
			'su --command env',
			'su - root -c env',
			'su -c "timeout 5 env"',
			'strace env',
			'ltrace env',
			'unshare env',
			'nsenter -t 1 env',
			'systemd-run --unit=test env',
			'xargs env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const preserved of [
			'env -- echo diagnostic value',
			'env echo diagnostic value',
			'env -i /bin/true',
			'su -c "echo diagnostic value"',
			'command -v env',
			'command -v set',
			'command -V printenv',
			'data/export top-secret-value',
			'logs/set data',
			'relative/dir/set data',
			'api/v1/env status=ok',
			'user/printenv error',
			'relative/set PATH=/usr/bin',
			'data/export FOO=bar',
			'/var/log/export',
			'/var/log/export data',
			'/var/log/set data',
			'/api/v1/env status=ok',
			'/opt/bin/printenv error',
			'/tmp/env status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts credential strings inside auth/pass containers without wiping benign fields', () => {
		for (const input of [
			'{"auth":["hunter2"]}',
			'{"auth":["hunter2","other"]}',
			'{"auth":["hunter2"],"status":"ok"}',
			'{"auth":{"value":"hunter2"}}',
			'auth = [hunter2]',
			'auth=[hunter2]',
			'auth: [hunter2]',
			'{"pass":["hunter2"]}',
			'pass = [hunter2]'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('hunter2');
		}
		expect(sanitizeDiagnosticText('auth = [hunter2]')).toBe('auth = [redacted]');
		expect(sanitizeDiagnosticText('pass = [hunter2]')).toBe('pass = [redacted]');
		const withStatus = sanitizeDiagnosticText('{"auth":["hunter2"],"status":"ok"}');
		expect(withStatus).toContain('"status":"ok"');
		const nested = sanitizeDiagnosticText(
			'{"auth":{"credentials":{"password":"deep-secret"},"mode":"oauth"}}'
		);
		expect(nested).not.toContain('deep-secret');
		expect(nested).toContain('"mode":"oauth"');
		expect(sanitizeDiagnosticText('{"auth":{"mode":"oauth"}}')).toBe(
			'{"auth":{"mode":"oauth"}}'
		);
		expect(sanitizeDiagnosticText('{"auth":["oauth","ldap"]}')).toBe(
			'{"auth":["oauth","ldap"]}'
		);
	});

	it('preserves benign auth/pass enum, metric, and percentage values', () => {
		for (const preserved of [
			'auth = none',
			'auth = oauth',
			'auth = ldap',
			'auth = required',
			'auth = oauth status=ok',
			'{"auth":"none"}',
			'{"auth":"oauth"}',
			'{"auth":"ldap"}',
			'pass = 100%',
			'pass = required',
			'pass = optional',
			'{"pass":"required"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(sanitizeDiagnosticText('auth = hunter2')).toBe('auth = [redacted]');
		expect(sanitizeDiagnosticText('{"pass":"hunter2"}')).toBe('{"pass":"[redacted]"}');
	});

	it('redacts native AGE secret-key lines as private key material', () => {
		const secret =
			'AGE-SECRET-KEY-1QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ';
		expect(sanitizeDiagnosticText(secret)).toBe('[redacted private key]');
		const assigned = sanitizeDiagnosticText(`key=${secret}`);
		expect(assigned).toBe('key=[redacted private key]');
		expect(assigned).not.toContain('AGE-SECRET-KEY-1');
	});

	it('redacts full relaxed auth/pass remainders while preserving sibling diagnostics', () => {
		for (const input of [
			'auth = oauth hunter2',
			'auth: oauth hunter2',
			'auth = none SECRETVALUE',
			'pass = required hunter2',
			'pass = 100% hunter2',
			'auth = oauth, hunter2',
			'auth = oauth "hunter2"',
			'auth = oauth [hunter2]',
			'auth = oauth\nhunter2',
			'--auth=oauth hunter2',
			'--pass required hunter2'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toContain('[redacted]');
			expect(cleaned).not.toMatch(/hunter2|SECRETVALUE/);
		}
		expect(sanitizeDiagnosticText('auth = oauth hunter2')).toBe('auth = [redacted]');
		expect(sanitizeDiagnosticText('auth: oauth hunter2')).toBe('auth: [redacted]');
		expect(sanitizeDiagnosticText('pass = required hunter2')).toBe('pass = [redacted]');
		expect(sanitizeDiagnosticText('pass = 100% hunter2')).toBe('pass = [redacted]');
		expect(sanitizeDiagnosticText('auth = oauth hunter2 status=ok')).toBe(
			'auth = [redacted] status=ok'
		);
		for (const preserved of [
			'auth = oauth status=ok',
			'auth: failed status=ok',
			'auth = oauth, status=ok',
			'pass = 100%',
			'auth = oauth'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts relaxed auth/pass values with trailing secrets after safe diagnostic siblings', () => {
		for (const input of [
			'auth = oauth, mode=oauth hunter2',
			'auth = oauth, mode=oauth, hunter2',
			'auth = oauth, mode=oauth SECRETVALUE',
			'auth = oauth status=ok hunter2',
			'pass = 100% (ok) status=ok hunter2',
			'auth = oauth, mode=oauth\nhunter2'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(input.startsWith('auth') ? 'auth = [redacted]' : 'pass = [redacted]');
			expect(cleaned).not.toMatch(/hunter2|SECRETVALUE/);
		}
		for (const preserved of [
			'auth = oauth, mode=oauth',
			'auth = oauth status=ok',
			'auth: failed status=ok',
			'pass = 100% (ok) status=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		const jsonInput = '{"message":"auth = oauth, mode=oauth hunter2","status":"ok"}';
		const cleanedJson = sanitizeDiagnosticText(jsonInput);
		expect(cleanedJson).not.toBeNull();
		expect(cleanedJson).not.toContain('hunter2');
		expect(() => JSON.parse(cleanedJson ?? '')).not.toThrow();
		expect(JSON.parse(cleanedJson ?? '')).toEqual({
			message: 'auth = [redacted]',
			status: 'ok'
		});
	});

	it('fails closed on path-qualified wrappers while preserving slash prose', () => {
		for (const input of [
			'/usr/bin/time env',
			'/usr/bin/timeout 5 env',
			'/usr/bin/sudo env',
			'/usr/bin/ionice env',
			'/usr/bin/nsenter -t 1 env',
			'./timeout 5 env',
			'bin/timeout 5 env',
			'env /usr/bin/timeout 5 env',
			'env ./timeout 5 env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const preserved of [
			'/var/log/set',
			'/var/log/export',
			'/api/v1/env',
			'/tmp/env',
			'/opt/bin/printenv',
			'data/export',
			'logs/set'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('handles wrapper option arguments, brace placeholders, and audited option maps', () => {
		for (const input of [
			'xargs -I {} env',
			'xargs --replace {} env',
			'xargs --replace={} env',
			'chrt -T 100000 -f 50 env',
			'chrt -P 200000 -f 50 env',
			'chrt -D 100000 -f 50 env',
			'unshare -S allow env',
			'unshare -R /tmp env',
			'unshare --root /tmp env',
			'unshare --setuid 0 env',
			'nsenter -t 1 -S 0 env',
			'nsenter -t 1 -G 0 env',
			'nsenter -t 1 --setuid 0 env',
			'ltrace -x x env',
			'ltrace -i env',
			'setsid --ctty env',
			'setsid --fork env',
			'setsid --wait env',
			'strace -o /tmp/trace.log env',
			'strace -e trace=openat env',
			'strace --trace-path /etc env',
			'strace --summary env',
			'su --session-command env',
			'su -s /bin/sh -c env',
			'taskset -c 0 env',
			'taskset 1 env',
			'chroot --userspec root:root / env',
			'flock --timeout 5 /tmp/lock env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const preserved of [
			'env -- echo diagnostic value',
			'env echo diagnostic value',
			'env -i /bin/true',
			'su -c "echo diagnostic value"',
			'command -v env',
			'command -v set',
			'command -V printenv'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts wrapped env invocations through audited split-argument options and conservative fallback', () => {
		for (const input of [
			'strace --inject open:error=EACCES env',
			'strace --fault open:error=EACCES env',
			'systemd-run --expand-environment no env',
			'systemd-run --expand-environment=no env',
			'strace --verbose all env',
			'strace --abbrev all env',
			'strace --raw all env',
			'systemd-run --path-property X=Y env',
			'systemd-run --socket-property X=Y env',
			'nsenter --wdns /tmp env',
			'nsenter -W /tmp env',
			'ltrace -d 2 env',
			'doas --user root env',
			'strace --future-split-option value env',
			'timeout --foreground 5 env',
			'taskset --unknown 1 env',
			'chroot --skip-chdir / env',
			'chroot --unknown / env',
			'flock --unknown /tmp/lock env',
			'chrt --unknown 1 env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const preserved of [
			'strace --quiet /bin/true',
			'strace --decode-fds /bin/true',
			'strace --quiet echo diagnostic value',
			'timeout 5 echo diagnostic value',
			'nice echo diagnostic value'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('fails closed on unterminated and malformed relaxed auth/pass containers', () => {
		for (const input of [
			'{"auth":["hunter2"',
			'{"auth":["hunter2",',
			'{"auth":{"value":"hunter2"',
			'{"auth":["hunter2], "status":"ok"}',
			'auth: [hunter2,'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('hunter2');
			expect(cleaned).toBe('[redacted environment dump]');
		}
	});

	it('preserves compound auth/pass metric and status keys', () => {
		for (const preserved of [
			'auth_rate=95',
			'auth_avg=2',
			'auth_percent=95',
			'auth_score=90',
			'auth_ok=true',
			'auth_expired=true',
			'pass_ok=true',
			'pass_used=5',
			'pass_remaining=5',
			'pass_ttl=60',
			'{"auth_rate":95}',
			'{"pass_ok":true}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'user_pass=hunter2',
			'db_pass=hunter2',
			'basic_auth=hunter2',
			'proxy_auth=hunter2',
			'auth_code=hunter2',
			'auth_hash=hunter2',
			'pass_word=hunter2',
			'pass_hash=hunter2',
			'--user-pass hunter2'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('hunter2');
		}
	});

	it('preserves expanded diagnostic Bearer/Basic prose while redacting opaque tokens', () => {
		for (const preserved of [
			'basic sanity check failed',
			'basic network check failed',
			'basic system check failed',
			'basic input validation failed',
			'basic configuration file missing',
			'basic auth check failed',
			'basic overview',
			'basic settings',
			'basic instructions',
			'basic analysis failed',
			'Bearer diagnostics'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const input of [
			'Bearer abcdef failed',
			'Bearer ABCDEF failed',
			'Bearer Abcdef expired',
			'Bearer abc-def failed',
			'Bearer alpha error',
			'Bearer failed',
			'Basic failed',
			'Bearer\nabcdef failed'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toMatch(/^(?:Bearer|Basic) \[redacted\]$/);
			expect(cleaned).not.toMatch(/abcdef|ABCDEF|Abcdef|abc-def|alpha|failed|expired|error/i);
		}
	});

	it('keeps nested sensitive JSON valid after redaction', () => {
		const inputs = [
			'{"auth":{"credentials":{"password":"deep-secret"},"mode":"oauth"}}',
			'{"auth":{"password":{"nested":"hunter2"}}}',
			'{"auth":{"credentials":["hunter2"],"mode":"oauth"}}',
			'{"auth":["hunter2"],"status":"ok"}',
			'{"password":123}',
			'{"password":{"nested":"hunter2"}}',
			'{"nested":{"credentials":["hunter2"],"mode":"oauth"}}'
		];
		for (const input of inputs) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toMatch(/deep-secret|hunter2/);
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
		}
		const withMode = sanitizeDiagnosticText(
			'{"auth":{"credentials":{"password":"deep-secret"},"mode":"oauth"}}'
		);
		expect(withMode).toContain('"mode":"oauth"');
		const multiline = sanitizeDiagnosticText(
			['{', '  "auth": {', '    "credentials": {', '      "password": "deep-secret"', '    },', '    "mode": "oauth"', '  }', '}'].join('\n')
		);
		expect(multiline).not.toContain('deep-secret');
		expect(multiline).toContain('"mode": "oauth"');
		expect(() => JSON.parse(multiline ?? '')).not.toThrow();
		expect(sanitizeDiagnosticText('{"passphrase":"[redacted]"}')).toBe(
			'{"passphrase":"[redacted]"}'
		);
		expect(sanitizeDiagnosticText('{"auth":"[redacted]"}')).toBe('{"auth":"[redacted]"}');
	});

	it('redacts wrapped env invocations across optional and required option arguments', () => {
		for (const input of [
			'xargs --replace env',
			'xargs --eof env',
			'xargs --max-lines env',
			'watch -q 1 env',
			'unshare -T --monotonic 100 env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
		for (const input of [
			'xargs -I {} env',
			'xargs --replace {} env',
			'xargs --replace={} env'
		]) {
			expect(sanitizeDiagnosticText(input)).toBe('[redacted environment dump]');
		}
	});

	it('preserves valid JSON while redacting embedded relaxed assignments and escaped containers', () => {
		for (const input of [
			'{"message":"auth = oauth","status":"ok"}',
			'{"message":"pass = 100%","status":"ok"}'
		]) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(input);
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
		}

		const quoted = sanitizeDiagnosticText('{"message":"auth = \\"hunter2\\"","status":"ok"}');
		expect(quoted).not.toContain('hunter2');
		expect(() => JSON.parse(quoted ?? '')).not.toThrow();
		expect(JSON.parse(quoted ?? '')).toEqual({
			message: 'auth = "[redacted]"',
			status: 'ok'
		});

		const escapedContainer = sanitizeDiagnosticText(
			'{"message":"auth = {\\"mode\\":\\"oauth\\",\\"password\\":\\"hunter2\\"}","status":"ok"}'
		);
		expect(escapedContainer).not.toContain('hunter2');
		expect(() => JSON.parse(escapedContainer ?? '')).not.toThrow();
		const parsed = JSON.parse(escapedContainer ?? '') as { message: string; status: string };
		expect(parsed.status).toBe('ok');
		expect(parsed.message).toContain('"mode":"oauth"');
		expect(parsed.message).toContain('"password":"[redacted]"');
	});

	it('fails closed on malformed relaxed auth/pass containers with bare members while keeping valid containers', () => {
		for (const input of ['auth = {hunter2}', '{"auth":{"hunter2"}}']) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe('[redacted environment dump]');
			expect(cleaned).not.toContain('hunter2');
		}
		expect(sanitizeDiagnosticText('auth = {"mode":"oauth","password":"hunter2"}')).toBe(
			'auth = {"mode":"oauth","password":"[redacted]"}'
		);
		for (const preserved of [
			'auth = {mode: oauth}',
			'auth = [oauth, ldap]',
			'{"auth":{"mode":"oauth"}}',
			'{"auth":["oauth","ldap"]}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('recursively sanitizes every decoded JSON string value including raw environment dumps', () => {
		for (const decoded of [
			'function foo { echo SEKRET; }',
			'env',
			'printenv',
			'export -p',
			'declare -p',
			'set',
			'if true; then echo SEKRET; fi',
			'/usr/bin/env',
			'command env'
		]) {
			const cleaned = sanitizeDiagnosticText(JSON.stringify({ message: decoded, status: 'ok' }));
			expect(cleaned).not.toBeNull();
			expect(cleaned).not.toContain('SEKRET');
			expect(cleaned).not.toContain('/usr/bin/env');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			expect(JSON.parse(cleaned ?? '')).toEqual({
				message: '[redacted environment dump]',
				status: 'ok'
			});
		}

		const deep = JSON.stringify({
			message: JSON.stringify({
				payload: JSON.stringify({ password: 'deepsecret0' })
			})
		});
		const cleanedDeep = sanitizeDiagnosticText(deep);
		expect(cleanedDeep).not.toBeNull();
		expect(cleanedDeep).not.toContain('deepsecret0');
		expect(() => JSON.parse(cleanedDeep ?? '')).not.toThrow();
		const deepOuter = JSON.parse(cleanedDeep ?? '') as { message: string };
		expect(deepOuter.message).not.toContain('deepsecret0');
		expect(() => JSON.parse(deepOuter.message)).not.toThrow();

		const nested = JSON.stringify({
			message: JSON.stringify({
				token: 'double-token',
				env: '/usr/bin',
				auth: { password: 'double-password' }
			})
		});
		const cleanedNested = sanitizeDiagnosticText(nested);
		expect(cleanedNested).not.toBeNull();
		expect(cleanedNested).not.toMatch(/double-token|double-password/);
		expect(cleanedNested).toContain('/usr/bin');
		expect(() => JSON.parse(cleanedNested ?? '')).not.toThrow();
		const nestedOuter = JSON.parse(cleanedNested ?? '') as { message: string };
		expect(() => JSON.parse(nestedOuter.message)).not.toThrow();
		expect(JSON.parse(nestedOuter.message)).toEqual({
			token: '[redacted]',
			env: '/usr/bin',
			auth: { password: '[redacted]' }
		});

		const chained = JSON.stringify({
			message: JSON.stringify({ token: JSON.stringify({ env: '/usr/bin' }) })
		});
		const cleanedChained = sanitizeDiagnosticText(chained);
		expect(cleanedChained).not.toContain('/usr/bin');
		expect(() => JSON.parse(cleanedChained ?? '')).not.toThrow();
		const chainedOuter = JSON.parse(cleanedChained ?? '') as { message: string };
		expect(JSON.parse(chainedOuter.message)).toEqual({ token: '[redacted]' });

		for (const preserved of [
			JSON.stringify({ message: '  hello  ', status: 'ok' }),
			JSON.stringify({ message: 'line1\nline2', status: 'ok' }),
			JSON.stringify({ message: '{"mode":"oauth"}', status: 'ok' })
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts JSON env objects as quoted markers while preserving valid JSON and sibling fields', () => {
		for (const [input, expected] of [
			['{"env":{"PATH":"/usr/bin","HOME":"/root"}}', '{"env":"[redacted environment]"}'],
			[
				'{"environment":{"PATH":"/usr/bin","HOME":"/root"}}',
				'{"environment":"[redacted environment]"}'
			],
			[
				'{"config":{"env":{"PATH":"/usr/bin"}},"mode":"oauth"}',
				'{"config":{"env":"[redacted environment]"},"mode":"oauth"}'
			]
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			expect(cleaned).toContain('[redacted environment]');
			expect(cleaned).not.toContain('/usr/bin');
			expect(cleaned).not.toContain('/root');
		}
		expect(
			JSON.parse(sanitizeDiagnosticText('{"config":{"env":{"PATH":"/usr/bin"}},"mode":"oauth"}') ?? '')
		).toEqual({
			config: { env: '[redacted environment]' },
			mode: 'oauth'
		});

		const inline = sanitizeDiagnosticText('failure context {"env":{"PATH":"/usr/bin"}} suffix');
		expect(inline).toContain('[redacted environment]');
		expect(inline).not.toContain('/usr/bin');
	});

	it('fails closed with valid JSON on adversarial nesting depth without stack overflow', () => {
		const inputs = [
			'['.repeat(5000) + '{"password":"deepsecret0"}' + ']'.repeat(5000),
			'{"a":'.repeat(5000) + '{"password":"deepsecret0"}' + '}'.repeat(5000),
			'{"auth":' +
				'['.repeat(5000) +
				'{"password":"deepsecret0"}' +
				']'.repeat(5000) +
				'}'
		];
		for (const input of inputs) {
			expect(() => sanitizeDiagnosticText(input)).not.toThrow();
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toBeNull();
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
		}

		const normal = '{"one":{"two":{"three":{"password":"small-secret","mode":"oauth"}}}}';
		const cleanedNormal = sanitizeDiagnosticText(normal);
		expect(cleanedNormal).not.toContain('small-secret');
		expect(JSON.parse(cleanedNormal ?? '')).toEqual({
			one: { two: { three: { password: '[redacted]', mode: 'oauth' } } }
		});
	});

	it('recursively sanitizes JSON string values embedded in inline prose fragments', () => {
		for (const [input, expected, secret] of [
			[
				'failure {"message":"function foo { echo SEKRET; }"} suffix',
				'failure {"message":"[redacted environment dump]"} suffix',
				'SEKRET'
			],
			[
				'prefix {"message":"printenv","status":"ok"} suffix',
				'prefix {"message":"[redacted environment dump]","status":"ok"} suffix',
				'printenv'
			],
			[
				'prefix {"message":"export -p","status":"ok"} suffix',
				'prefix {"message":"[redacted environment dump]","status":"ok"} suffix',
				'export -p'
			],
			[
				'prefix {"message":"if true; then echo SEKRET; fi","status":"ok"} suffix',
				'prefix {"message":"[redacted environment dump]","status":"ok"} suffix',
				'SEKRET'
			],
			[
				'start {"message":"{\\"password\\":\\"deepsecret0\\"}"} end',
				'start {"message":"{\\"password\\":\\"[redacted]\\"}"} end',
				'deepsecret0'
			],
			[
				'before { "message": "printenv", "status": "ok" } after',
				'before { "message": "[redacted environment dump]", "status": "ok" } after',
				'printenv'
			]
		] as Array<[string, string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain(secret);
		}
		for (const preserved of [
			'ordinary prose with {placeholder} and "quoted {text}" stays',
			'shell snippet echo {a,b} stays'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts mixed-case and unicode-escaped credential keys while preserving metric exemptions', () => {
		for (const [input, key] of [
			['{"pASSWORD":"deepsecret0"}', 'pASSWORD'],
			['{"\\u0070ASSWORD":"deepsecret0"}', '\\u0070ASSWORD'],
			['{"tOKEN":"deepsecret0"}', 'tOKEN'],
			['{"sEcReT":"deepsecret0"}', 'sEcReT'],
			['{"pASSWORD_hash":"deepsecret0"}', 'pASSWORD_hash'],
			['{"apiKEY":"deepsecret0"}', 'apiKEY'],
			['{"privateKEY":"deepsecret0"}', 'privateKEY']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			const parsed = JSON.parse(cleaned ?? '') as Record<string, string>;
			expect(parsed).toEqual({ [JSON.parse(`"${key}"`)]: '[redacted]' });
		}
		for (const preserved of [
			'{"auth_status":"ok"}',
			'{"pass_rate":95}',
			'{"promptTokens":12}',
			'{"maxApiKeys":4}',
			'{"token_count":7}',
			'{"authStatus":"ok"}',
			'{"passRate":95}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('preserves benign scalar env/environment JSON strings while still redacting assignments', () => {
		for (const preserved of [
			'{"env":"production"}',
			'{"environment":"production"}',
			'{"env":"/usr/bin"}',
			'{"message":"{\\"env\\":\\"production\\"}"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		const credentialEnv = sanitizeDiagnosticText('{"env":"password=hunter2"}');
		expect(credentialEnv).not.toBeNull();
		expect(credentialEnv).not.toContain('hunter2');
		expect(() => JSON.parse(credentialEnv ?? '')).not.toThrow();
		expect(JSON.parse(credentialEnv ?? '')).toEqual({ env: 'password=[redacted]' });
	});

	it('redacts mixed-case compound credential keys while preserving normal compounds and metrics', () => {
		for (const [input, key] of [
			['{"pASSWORDHash":"deepsecret0"}', 'pASSWORDHash'],
			['{"\\u0070ASSWORDHash":"deepsecret0"}', '\\u0070ASSWORDHash'],
			['{"tOKENHash":"deepsecret0"}', 'tOKENHash'],
			['{"\\u0074OKENHash":"deepsecret0"}', '\\u0074OKENHash'],
			['{"uSERpASSWORD":"deepsecret0"}', 'uSERpASSWORD']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			const parsed = JSON.parse(cleaned ?? '') as Record<string, string>;
			expect(parsed).toEqual({ [JSON.parse(`"${key}"`)]: '[redacted]' });
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"pASSWORDHash\\":\\"deepsecret0\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"pASSWORDHash\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('deepsecret0');

		for (const preserved of [
			'{"userName":"ok"}',
			'{"tokenizer":"failed"}',
			'{"authStatus":"ok"}',
			'{"passRate":95}',
			'{"promptTokens":12}',
			'{"maxApiKeys":4}',
			'{"auth_status":"ok"}',
			'{"pass_rate":95}',
			'{"token_count":7}',
			'{"max_api_keys":3}',
			'{"max_keys":4}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('uses exact lexeme segmentation for mixed-case compound credential keys without over-redacting safe words', () => {
		for (const [input, key] of [
			['{"PASSWORDHASH":"deepsecret0"}', 'PASSWORDHASH'],
			['{"pAsswordHash":"deepsecret0"}', 'pAsswordHash'],
			['{"\\u0070AsswordHash":"deepsecret0"}', '\\u0070AsswordHash'],
			['{"USERPASSWORD":"deepsecret0"}', 'USERPASSWORD']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			const parsed = JSON.parse(cleaned ?? '') as Record<string, string>;
			expect(parsed).toEqual({ [JSON.parse(`"${key}"`)]: '[redacted]' });
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"PASSWORDHASH\\":\\"deepsecret0\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"PASSWORDHASH\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('deepsecret0');

		for (const preserved of [
			'{"tOKENizer":"failed"}',
			'{"tokenizer":"failed"}',
			'{"pASSWORDless":true}',
			'{"passwordless":true}',
			'{"mAXAPIKEYS":4}',
			'{"maxApiKeys":4}',
			'{"max_api_keys":3}',
			'{"maxapikeys":4}',
			'{"sECRETary":"ok"}',
			'{"secretary":"ok"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts mixed-case credential stems with digit or unknown suffixes while preserving safe exemptions', () => {
		for (const [input, key] of [
			['{"pASSWORD2":"deepsecret0"}', 'pASSWORD2'],
			['{"\\u0070ASSWORD2":"deepsecret0"}', '\\u0070ASSWORD2'],
			['{"pASSWORD2Hash":"deepsecret0"}', 'pASSWORD2Hash'],
			['{"pASSWORDReset":"deepsecret0"}', 'pASSWORDReset'],
			['{"pAsswordHash2":"deepsecret0"}', 'pAsswordHash2'],
			['{"APIKEYHEADER":"deepsecret0"}', 'APIKEYHEADER']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			const parsed = JSON.parse(cleaned ?? '') as Record<string, string>;
			expect(parsed).toEqual({ [JSON.parse(`"${key}"`)]: '[redacted]' });
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"pASSWORD2\\":\\"deepsecret0\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"pASSWORD2\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('deepsecret0');

		for (const preserved of [
			'{"tOKENizer":"failed"}',
			'{"tokenizer":"failed"}',
			'{"pASSWORDless":true}',
			'{"passwordless":true}',
			'{"mAXAPIKEYS":4}',
			'{"maxApiKeys":4}',
			'{"max_api_keys":3}',
			'{"maxapikeys":4}',
			'{"sECRETary":"ok"}',
			'{"secretary":"ok"}',
			'{"auth_status":"ok"}',
			'{"auth_mode":"oauth"}',
			'{"auth_rate":2}',
			'{"auth_avg":4}',
			'{"auth_percent":50}',
			'{"auth_score":1}',
			'{"auth_ok":true}',
			'{"auth_expired":false}',
			'{"pass_rate":95}',
			'{"pass_count":1}',
			'{"max_pass":10}',
			'{"pass_ok":true}',
			'{"pass_used":1}',
			'{"pass_remaining":5}',
			'{"pass_ttl":30}',
			'{"token_count":7}',
			'{"max_keys":4}',
			'{"public_keys":3}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts xkey compounds while preserving safe lexeme compounds across JSON and assignments', () => {
		for (const [input, key] of [
			['{"XKEYHEADER":"deepsecret0"}', 'XKEYHEADER'],
			['{"MYXKEY":"deepsecret0"}', 'MYXKEY'],
			['{"XKEYReset":"deepsecret0"}', 'XKEYReset'],
			['{"\\u0058KEYHEADER":"deepsecret0"}', '\\u0058KEYHEADER']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			const parsed = JSON.parse(cleaned ?? '') as Record<string, string>;
			expect(parsed).toEqual({ [JSON.parse(`"${key}"`)]: '[redacted]' });
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"XKEYHEADER\\":\\"deepsecret0\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"XKEYHEADER\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('deepsecret0');
		expect(sanitizeDiagnosticText('XKEYHEADER=deepsecret0')).toBe('XKEYHEADER=[redacted]');

		for (const preserved of [
			'{"tokenize":"ok"}',
			'{"tokenizerConfig":"ok"}',
			'{"TOKENIZER_CONFIG":"ok"}',
			'{"passwordlessMode":"ok"}',
			'{"passwordlessEnabled":true}',
			'{"secretaryGeneral":"ok"}',
			'{"secretive":"ok"}',
			'{"maxApiKeysExtended":4}',
			'tokenize: ok',
			'tokenizerConfig=ok'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts maxpassword compounds while preserving abnormal-case safe lexeme and metric identifiers', () => {
		for (const [input, key] of [
			['{"maxpassword":"deepsecret0"}', 'maxpassword'],
			['{"MAXPASSWORD":"deepsecret0"}', 'MAXPASSWORD'],
			['{"maxpasswordHash":"deepsecret0"}', 'maxpasswordHash'],
			['{"modepassword":"deepsecret0"}', 'modepassword'],
			['{"statuspassword":"deepsecret0"}', 'statuspassword']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).not.toContain('deepsecret0');
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			const parsed = JSON.parse(cleaned ?? '') as Record<string, string>;
			expect(parsed).toEqual({ [key]: '[redacted]' });
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"maxpassword\\":\\"deepsecret0\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"maxpassword\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('deepsecret0');
		expect(sanitizeDiagnosticText('maxpassword=deepsecret0')).toBe('maxpassword=[redacted]');
		expect(sanitizeDiagnosticText('maxpassword: deepsecret0')).toBe('maxpassword: [redacted]');

		for (const preserved of [
			'{"passWoRDlessMoDe":"ok"}',
			'passWoRDlessMoDe=ok',
			'{"SecretAryGENEraL":"ok"}',
			'{"tokenIzer_cOnfIG":"ok"}',
			'{"TOKENIzE":"ok"}',
			'{"mAX_TOKENS":"ok"}',
			'{"pROMPT_TOKENS":"ok"}',
			'{"mAX_API_KEYS":4}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts pass/auth compounds with credential suffixes despite safe-context prefixes', () => {
		for (const [input, expected] of [
			['max_pass_hash=hunter2', 'max_pass_hash=[redacted]'],
			['max_pass_code=hunter2', 'max_pass_code=[redacted]'],
			['max_auth_code=hunter2', 'max_auth_code=[redacted]'],
			['modepasshash=hunter2', 'modepasshash=[redacted]'],
			['maxpasshash: hunter2', 'maxpasshash: [redacted]'],
			['{"maxPassHash":"hunter2"}', '{"maxPassHash":"[redacted]"}'],
			['{"max_auth_hash":"hunter2"}', '{"max_auth_hash":"[redacted]"}']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"maxpasshash\\":\\"hunter2\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"maxpasshash\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('hunter2');
		expect(() => JSON.parse(sanitizeDiagnosticText('{"maxPassHash":"hunter2"}') ?? '')).not.toThrow();

		for (const preserved of [
			'max_pass=5',
			'{"max_pass":5}',
			'max_api_keys=3',
			'{"mAX_API_KEYS":4}',
			'{"auth_status":"ok"}',
			'{"pass_rate":95}',
			'{"token_count":7}',
			'{"max_tokens":4096}',
			'{"prompt_tokens":12}',
			'{"passWoRDlessMoDe":"ok"}',
			'{"SecretAryGENEraL":"ok"}',
			'{"tokenIzer_cOnfIG":"ok"}',
			'{"TOKENIzE":"ok"}',
			'{"mAX_TOKENS":"ok"}',
			'{"pROMPT_TOKENS":"ok"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts collapsed unknown pass/auth suffixes while preserving plural auth-key metrics', () => {
		for (const [input, expected] of [
			['maxpasspin=hunter2', 'maxpasspin=[redacted]'],
			['maxpasspwd=hunter2', 'maxpasspwd=[redacted]'],
			['maxpasspin: hunter2', 'maxpasspin: [redacted]'],
			['maxpassxyz=hunter2', 'maxpassxyz=[redacted]'],
			['{"maxpasspin":"hunter2"}', '{"maxpasspin":"[redacted]"}'],
			['{"MAXPASSPIN":"hunter2"}', '{"MAXPASSPIN":"[redacted]"}'],
			['{"maxpassotp":"hunter2"}', '{"maxpassotp":"[redacted]"}'],
			['{"maxpassjwt":"hunter2"}', '{"maxpassjwt":"[redacted]"}'],
			['{"maxpassseed":"hunter2"}', '{"maxpassseed":"[redacted]"}'],
			['{"maxpasscert":"hunter2"}', '{"maxpasscert":"[redacted]"}'],
			['{"maxauthpin":"hunter2"}', '{"maxauthpin":"[redacted]"}'],
			['{"maxauthxyz":"hunter2"}', '{"maxauthxyz":"[redacted]"}']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
		}
		const inline = sanitizeDiagnosticText(
			'start {"message":"{\\"maxpasspin\\":\\"hunter2\\"}"} end'
		);
		expect(inline).toBe('start {"message":"{\\"maxpasspin\\":\\"[redacted]\\"}"} end');
		expect(inline).not.toContain('hunter2');

		for (const preserved of [
			'max_auth_keys=3',
			'{"max_auth_keys":3}',
			'MAX_AUTH_KEYS=3',
			'auth_keys_max=3',
			'max_api_keys=3',
			'{"mAX_API_KEYS":4}',
			'max_pass=5',
			'{"max_pass":5}',
			'{"auth_status":"ok"}',
			'{"auth_mode":"oauth"}',
			'{"auth_rate":2}',
			'{"pass_rate":95}',
			'{"pass_count":1}',
			'{"pass_ok":true}',
			'{"pass_used":1}',
			'{"pass_remaining":5}',
			'{"pass_ttl":30}',
			'{"tokenizer":"failed"}',
			'{"passwordless":true}',
			'{"secretary":"ok"}',
			'{"secretive":"ok"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const [input, expected] of [
			['auth_key=hunter2', 'auth_key=[redacted]'],
			['{"auth_key":"hunter2"}', '{"auth_key":"[redacted]"}'],
			['max_auth_key=hunter2', 'max_auth_key=[redacted]'],
			['auth_keys=hunter2', 'auth_keys=[redacted]']
		] as Array<[string, string]>) {
			expect(sanitizeDiagnosticText(input)).toBe(expected);
		}
	});

	it('sanitizes JSON array and index fragments while preserving benign bracket prose', () => {
		for (const [input, expected, forbidden] of [
			[
				'foo["{\\"password\\":\\"deepsecret0\\"}"]',
				'foo["{\\"password\\":\\"[redacted]\\"}"]',
				'deepsecret0'
			],
			[
				'foo["printenv"]',
				'foo["[redacted environment dump]"]',
				'printenv'
			],
			[
				'foo["export -p"]',
				'foo["[redacted environment dump]"]',
				'export -p'
			],
			[
				'foo["function foo { echo SEKRET; }"]',
				'foo["[redacted environment dump]"]',
				'SEKRET'
			],
			[
				'foo["{\\"env\\":\\"{\\\"PATH\\\":\\\"/usr/bin\\\"}\\"}"]',
				'foo["{\\"env\\":\\"[redacted environment]\\"}"]',
				'/usr/bin'
			]
		] as Array<[string, string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain(forbidden);
		}
		for (const preserved of [
			'foo["auth = oauth"]',
			'foo["pass = 100% (ok)"]',
			'prefix foo["auth = oauth"] suffix',
			'foo["Basic authentication failed"]',
			'arr[0]',
			'foo["key"]'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('redacts recognized raw environment maps recursively inside JSON structures', () => {
		for (const [input, expected] of [
			[
				'arr[{"PATH":"/usr/bin","HOME":"/root"}]',
				'arr["[redacted environment]"]'
			],
			[
				'prefix [{"PATH":"/usr/bin","HOME":"/root"}] suffix',
				'prefix ["[redacted environment]"] suffix'
			],
			[
				'prefix {"config":{"PATH":"/usr/bin","HOME":"/root"}} suffix',
				'prefix {"config":"[redacted environment]"} suffix'
			],
			[
				'prefix {"outer":[{"PATH":"/usr/bin"}]} suffix',
				'prefix {"outer":["[redacted environment]"]} suffix'
			],
			[
				'{"outer":[{"PATH":"/usr/bin"}]}',
				'{"outer":["[redacted environment]"]}'
			],
			[
				'failure context {"PATH": "/usr/bin", "HOME": "/root"}',
				'failure context [redacted environment]'
			]
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('/usr/bin');
			expect(cleaned).not.toContain('/root');
		}
		expect(
			sanitizeDiagnosticText('{"config":{"env":{"PATH":"/usr/bin"}},"mode":"oauth"}')
		).toBe('{"config":{"env":"[redacted environment]"},"mode":"oauth"}');
		expect(() => JSON.parse(sanitizeDiagnosticText('{"outer":[{"PATH":"/usr/bin"}]}') ?? '')).not.toThrow();
	});

	it('protects valid inline JSON fragments from prose redactors and preserves exact boundaries', () => {
		for (const [input, expected] of [
			[
				'prefix {"password":"deepsecret0"} suffix',
				'prefix {"password":"[redacted]"} suffix'
			],
			[
				'prefix {"note":"ok","password":"deepsecret0"} suffix',
				'prefix {"note":"ok","password":"[redacted]"} suffix'
			],
			[
				'prefix {"\\u0070ASSWORD":"deepsecret0"} suffix',
				'prefix {"\\u0070ASSWORD":"[redacted]"} suffix'
			],
			[
				'before {\n  "message": "printenv",\n  "password": "deepsecret0"\n} after',
				'before {\n  "message": "[redacted environment dump]",\n  "password": "[redacted]"\n} after'
			],
			[
				'keep __CHV_INLINE_JSON_FRAGMENT_0__ then {"password":"deepsecret0"} done',
				'keep __CHV_INLINE_JSON_FRAGMENT_0__ then {"password":"[redacted]"} done'
			],
			[
				'prefix-{"message":"{\\"password\\":\\"deepsecret0\\"}"} suffix',
				'prefix-{"message":"{\\"password\\":\\"[redacted]\\"}"} suffix'
			],
			[
				'prefix.{"message":"function foo { echo SEKRET; }"} suffix',
				'prefix.{"message":"[redacted environment dump]"} suffix'
			],
			[
				'prefix-{"env":"{\\"PATH\\":\\"/usr/bin\\",\\"HOME\\":\\"/root\\"}"} suffix',
				'prefix-{"env":"[redacted environment]"} suffix'
			],
			[
				'a {"env":"production"}{"env":"{\\"PATH\\":\\"/usr/bin\\"}"} suffix',
				'a {"env":"production"}{"env":"[redacted environment]"} suffix'
			],
			['prefix-{"password":"deepsecret0"} suffix', 'prefix-{"password":"[redacted]"} suffix'],
			[
				'prefix-[{"password":"deepsecret0"}] suffix',
				'prefix-[{"password":"[redacted]"}] suffix'
			],
			[
				'prefix"{"password":"deepsecret0"}"suffix',
				'prefix"{"password":"[redacted]"}"suffix'
			]
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('deepsecret0');
		}
		for (const preserved of [
			'ordinary prose {"message":"auth = oauth","status":"ok"} suffix',
			'prefix {"message":"Basic authentication failed"} suffix',
			'a {"message":"auth = oauth"}{"message":"pass = 100% (ok)"} b',
			'prefix-{"message":"auth = oauth"} suffix'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		expect(
			sanitizeDiagnosticText('failure context {"PATH": "/usr/bin", "HOME": "/root"}')
		).toBe('failure context [redacted environment]');
	});

	it('redacts encoded environment JSON containers under scalar env keys recursively', () => {
		for (const [input, expected] of [
			[
				'{"env":"{\\"PATH\\":\\"/usr/bin\\",\\"HOME\\":\\"/root\\"}"}',
				'{"env":"[redacted environment]"}'
			],
			[
				'{"environment":"{\\"PATH\\":\\"/usr/bin\\"}"}',
				'{"environment":"[redacted environment]"}'
			],
			[
				'{"message":"{\\"env\\":\\"{\\\\\\"PATH\\\\\\":\\\\\\"/usr/bin\\\\\\"}\\"}"}',
				'{"message":"{\\"env\\":\\"[redacted environment]\\"}"}'
			]
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(() => JSON.parse(cleaned ?? '')).not.toThrow();
			expect(cleaned).not.toContain('/usr/bin');
			expect(cleaned).not.toContain('/root');
		}
		const nested = sanitizeDiagnosticText(
			'{"message":"{\\"env\\":\\"{\\\\\\"PATH\\\\\\":\\\\\\"/usr/bin\\\\\\"}\\"}"}'
		);
		const outer = JSON.parse(nested ?? '') as { message: string };
		expect(JSON.parse(outer.message)).toEqual({ env: '[redacted environment]' });

		for (const preserved of [
			'{"env":"production"}',
			'{"environment":"production"}',
			'{"env":"/usr/bin"}',
			'{"message":"{\\"env\\":\\"production\\"}"}'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
	});

	it('preserves safe parenthesized relaxed annotations and mode siblings without orphan delimiters', () => {
		for (const preserved of [
			'pass = 100% (ok)',
			'auth = oauth (active)',
			'auth = oauth, mode=oauth'
		]) {
			expect(sanitizeDiagnosticText(preserved)).toBe(preserved);
		}
		for (const [input, expected] of [
			['auth = oauth hunter2', 'auth = [redacted]'],
			['auth = oauth, hunter2', 'auth = [redacted]'],
			['auth = oauth "hunter2"', 'auth = [redacted]'],
			['pass = hunter2 (ok)', 'pass = [redacted]'],
			['auth = oauth (secret)', 'auth = [redacted]'],
			['pass = 100% (ok) hunter2', 'pass = [redacted]']
		] as Array<[string, string]>) {
			const cleaned = sanitizeDiagnosticText(input);
			expect(cleaned).toBe(expected);
			expect(cleaned).not.toContain('hunter2');
			expect(cleaned).not.toContain(')');
		}
	});

	it('parses related events only when supplied, redacts them, and bounds the history', () => {
		expect(normalizeTaskGetResponse({ detail: baseDetail })?.related_events).toEqual([]);

		const supplied = normalizeTaskGetResponse({
			detail: {
				...baseDetail,
				related_events: [
					{
						event_id: 'evt-1',
						type: 'task.progress',
						severity: 'info',
						message: 'started',
						occurred_unix_ms: 1_700_000_000_000
					}
				]
			}
		});
		expect(supplied?.related_events).toHaveLength(1);
		expect(supplied?.related_events[0]).toMatchObject({
			event_id: 'evt-1',
			type: 'task.progress',
			message: 'started',
			occurred_unix_ms: 1_700_000_000_000
		});

		const many = Array.from({ length: MAX_RELATED_EVENTS + 25 }, (_, index) => ({
			event_id: `evt-${index}`,
			type: 'task.progress',
			severity: 'info',
			message: `event ${index}`,
			occurred_unix_ms: 1_700_000_000_000 + index
		}));
		const bounded = normalizeTaskGetResponse({
			detail: { ...baseDetail, events: many }
		});
		expect(bounded?.related_events).toHaveLength(MAX_RELATED_EVENTS);
	});

	it('paginates related events and clamps out-of-range pages', () => {
		const events = Array.from({ length: 12 }, (_, index) => ({
			event_id: `evt-${index}`,
			type: 'event',
			severity: 'info',
			message: `event ${index}`,
			occurred_at: null,
			occurred_unix_ms: index
		}));
		const page1 = paginateRelatedEvents(events, 1);
		expect(page1.items).toHaveLength(5);
		expect(page1).toMatchObject({ page: 1, totalPages: 3, total: 12, hasPrevious: false, hasNext: true });

		const page3 = paginateRelatedEvents(events, 3);
		expect(page3.items).toHaveLength(2);
		expect(page3.hasNext).toBe(false);

		const clamped = paginateRelatedEvents(events, 99);
		expect(clamped.page).toBe(3);
		expect(clamped.items).toHaveLength(2);
	});
});

describe('task load error classification', () => {
	it('distinguishes forbidden, not-found, and unavailable without echoing upstream bodies', () => {
		const secretError = { status: 503, message: 'password=leaked-token internal stack' };
		expect(classifyTaskLoadError({ status: 403, message: 'secret' }).state).toBe('forbidden');
		expect(classifyTaskLoadError({ status: 401 }).state).toBe('forbidden');
		expect(classifyTaskLoadError({ status: 404 }).state).toBe('not_found');
		const unavailable = classifyTaskLoadError(secretError);
		expect(unavailable.state).toBe('unavailable');
		expect(JSON.stringify(unavailable)).not.toContain('leaked-token');
		expect(JSON.stringify(unavailable)).not.toContain('internal stack');
		expect(classifyTaskLoadError(new Error('network down')).state).toBe('unavailable');
		expect(classifyTaskLoadError(null).state).toBe('unavailable');
	});
});

describe('task detail formatting helpers', () => {
	it('includes a timezone in formatted timestamps and handles missing timestamps honestly', () => {
		const formatted = formatTaskTimestamp(1_700_000_000_000);
		expect(formatted).toMatch(/2023/);
		expect(formatted).toMatch(/(UTC|GMT|[A-Z]{2,5})/);
		expect(formatTaskTimestamp(null)).toBe('Not recorded');
		expect(formatTaskTimestamp(undefined)).toBe('Not recorded');
	});

	it('formats durations from real timestamps only', () => {
		expect(formatTaskDuration(1000, 1000 + 500)).toBe('< 1s');
		expect(formatTaskDuration(1000, 1000 + 5_000)).toBe('5s');
		expect(formatTaskDuration(1000, 1000 + 125_000)).toBe('2m 5s');
		expect(formatTaskDuration(1000, 1000 + 3_725_000)).toBe('1h 2m');
		expect(formatTaskDuration(null, null)).toBe('Not recorded');
	});

	it('only marks supported resource kinds as linkable targets', () => {
		expect(canLinkTaskTarget('vm', 'vm-1')).toBe(true);
		expect(canLinkTaskTarget('node', 'node-1')).toBe(true);
		expect(canLinkTaskTarget('vm', '')).toBe(false);
		expect(canLinkTaskTarget('job', 'job-1')).toBe(false);
	});
});
