/**
 * Task detail contract helpers (#1126).
 *
 * `/v1/tasks/get` returns `{ detail: TaskListItem }`. The UI normalizes that
 * response into an explicit display model, classifies authorization/not-found
 * failures without leaking upstream error bodies, and defensively redacts
 * credentials or raw environment dumps from journaled diagnostics.
 */
import type { TaskListItem } from '#lib/bff/types.ts';

export type TaskDetailErrorState = 'forbidden' | 'not_found' | 'unavailable';

export interface TaskRelatedEvent {
	event_id: string;
	type: string;
	severity: string;
	message: string;
	occurred_at: string | null;
	occurred_unix_ms: number | null;
}

export interface TaskDetail {
	task_id: string;
	status: string;
	operation: string;
	resource_kind: string;
	resource_id: string;
	resource_name?: string;
	actor: string;
	started_unix_ms: number | null;
	finished_unix_ms: number | null;
	failure_summary?: string;
	error_code: string | null;
	error_message: string | null;
	related_events: TaskRelatedEvent[];
}

export interface TaskLoadErrorInfo {
	state: TaskDetailErrorState;
	title: string;
	description: string;
}

export interface RelatedEventsPage {
	items: TaskRelatedEvent[];
	page: number;
	pageSize: number;
	total: number;
	totalPages: number;
	hasPrevious: boolean;
	hasNext: boolean;
}

export const RELATED_EVENTS_PAGE_SIZE = 5;
export const MAX_RELATED_EVENTS = 200;

function isRecord(value: unknown): value is Record<string, unknown> {
	return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function readString(obj: Record<string, unknown>, key: string): string {
	const value = obj[key];
	return typeof value === 'string' ? value.trim() : '';
}

function readNumber(obj: Record<string, unknown>, key: string): number | null {
	const value = obj[key];
	if (typeof value === 'number' && Number.isFinite(value)) return value;
	if (typeof value === 'string' && value.trim().length > 0) {
		const parsed = Number(value);
		if (Number.isFinite(parsed)) return parsed;
	}
	return null;
}

function readTime(obj: Record<string, unknown>, key: string): number | null {
	const numeric = readNumber(obj, key);
	if (numeric !== null) return numeric;
	const text = readString(obj, key);
	if (!text) return null;
	const parsed = Date.parse(text);
	return Number.isFinite(parsed) ? parsed : null;
}

function findMatchingStructuredClose(text: string, openIndex: number): number {
	const open = text[openIndex];
	if (open !== '{' && open !== '[') return -1;
	const stack: string[] = [open === '{' ? '}' : ']'];
	let quote: string | null = null;
	let escaped = false;
	for (let i = openIndex + 1; i < text.length; i++) {
		const ch = text[i];
		if (quote) {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				continue;
			}
			if (ch === quote) {
				if (quote === "'" && text[i + 1] === "'") {
					i += 1;
					continue;
				}
				quote = null;
			}
			continue;
		}
		if (ch === '"' || ch === "'") {
			quote = ch;
			continue;
		}
		if (ch === '{' || ch === '[') {
			stack.push(ch === '{' ? '}' : ']');
			continue;
		}
		if (ch === '}' || ch === ']') {
			if (stack[stack.length - 1] !== ch) return -1;
			stack.pop();
			if (stack.length === 0) return i;
		}
	}
	return -1;
}

/**
 * Replace labeled structured environment values (`env: {...}`, `env: [...]`,
 * JSON `"env": [...]`, Kubernetes `- env: [...]`) with a single marker while
 * preserving the surrounding diagnostic text. Key boundaries reject
 * hyphenated labels such as `my-env: {...}`.
 */
function redactStructuredEnvAssignments(text: string): string {
	const labelPattern =
		/(^|[^A-Za-z0-9_.-])(["']?)(?:environment_variables|environment|env_vars|env)\2(?![A-Za-z0-9_.-])[ \t]*[:=][ \t]*/gi;
	let result = '';
	let lastIndex = 0;
	let match: RegExpExecArray | null;
	while ((match = labelPattern.exec(text)) !== null) {
		const valueStart = match.index + match[0].length;
		const open = text[valueStart];
		if (open !== '{' && open !== '[') continue;
		const closeIndex = findMatchingStructuredClose(text, valueStart);
		if (closeIndex === -1) continue;
		// Keep the label and separator; only the structured value is hidden.
		result += text.slice(lastIndex, valueStart) + '[redacted environment]';
		lastIndex = closeIndex + 1;
		labelPattern.lastIndex = lastIndex;
	}
	return result + text.slice(lastIndex);
}

// Explicit process-environment variable keys: known shell/system variables,
// proxy/path variables, and raw shell assignments. Uppercase diagnostic
// mappings using YAML `:` require a known env key so fields such as CODE,
// STATUS, and RETRY are preserved.
const knownEnvKeys = new Set([
	'path',
	'home',
	'user',
	'username',
	'shell',
	'pwd',
	'lang',
	'term',
	'hostname',
	'tmpdir',
	'ld_library_path',
	'kubeconfig',
	'docker_host',
	'gopath',
	'aws_region'
]);
const knownUpperEnvKeys = new Set(
	Array.from(knownEnvKeys, (key) => key.toUpperCase())
);
const knownEnvPrefixes = ['CHV_', 'AWS_', 'DOCKER_', 'KUBE'];

const diagnosticFieldWords = new Set([
	'code',
	'status',
	'retry',
	'error',
	'message',
	'reason',
	'detail',
	'details',
	'severity',
	'operation',
	'actor',
	'attempt',
	'attempts',
	'elapsed',
	'duration',
	'timeout',
	'result',
	'state',
	'level',
	'host',
	'method',
	'request',
	'id',
	'task',
	'trace',
	'span',
	'msg',
	'err',
	'type',
	'http',
	'ms',
	'us',
	'ns'
]);
const diagnosticSuffixWords = new Set([
	'id',
	'ms',
	'us',
	'ns',
	'sec',
	'secs',
	'seconds',
	'status',
	'code',
	'type',
	'msg',
	'message',
	'err',
	'error',
	'reason',
	'detail',
	'details',
	'duration',
	'elapsed',
	'level',
	'method',
	'attempt',
	'attempts',
	'retry',
	'severity',
	'state',
	'result'
]);

function hasDiagnosticKeyShape(key: string): boolean {
	const words = splitIdentifierWords(key);
	if (words.length === 0) return false;
	if (words.every((word) => diagnosticFieldWords.has(word))) return true;
	return words.length > 1 && diagnosticSuffixWords.has(words[words.length - 1]);
}

/**
 * A key containing `path` is a diagnostic when it names a request/route path
 * (`request_path`, `route_path`, `REQUEST_PATH`) or a metric/diagnostic about
 * paths (`PATH_LENGTH`, `PATH_STATUS`). Plain `PATH` and environment-style
 * path variables (`STATUS_PATH`, `PATH_TO_STATUS_FILE`, `LD_LIBRARY_PATH`)
 * remain environment keys.
 */
function isDiagnosticPathKeyName(key: string): boolean {
	const words = splitIdentifierWords(key);
	if (!words.includes('path') || words.length === 1) return false;
	const last = words[words.length - 1];
	if (last === 'path') {
		// Route-path diagnostics only when `path` is terminal and preceded by a
		// route/request context word (`request_path`, `route_path`, ...).
		return words
			.slice(0, -1)
			.some((word) => ['request', 'route', 'http', 'https', 'url', 'uri'].includes(word));
	}
	return (
		diagnosticSuffixWords.has(last) ||
		['length', 'size', 'count', 'limit'].includes(last)
	);
}

/**
 * Recognize actual process-environment variable names/patterns only. Unknown
 * uppercase assignments are diagnostic/logfmt fields unless they match a
 * known environment variable or env prefix (`CHV_`, `AWS_`, `DOCKER_`, ...).
 */
function isKnownEnvName(key: string): boolean {
	const lower = key.toLowerCase();
	const upper = key.toUpperCase();
	const isUpperKey = key === upper && /[A-Z]/.test(key);
	// Exact known variables win over diagnostic word matching (`DOCKER_HOST`,
	// `HOSTNAME`, `PATH`, `LD_LIBRARY_PATH`, ...).
	if (knownEnvKeys.has(lower)) return true;
	if (isUpperKey && knownUpperEnvKeys.has(upper)) return true;
	if (isDiagnosticPathKeyName(key) || hasDiagnosticKeyShape(key)) return false;
	const identifierValid = isUpperKey
		? /^[A-Z][A-Z0-9_]*$/.test(key)
		: /^[a-z][a-z0-9_]*$/.test(key);
	// Any remaining path-named variable (`PATH_TO_STATUS_FILE`, `STATUS_PATH`,
	// `REQUEST_PATH_FILE`, `ENDPOINT_PATH`, ...) is an environment-style path.
	if (identifierValid && splitIdentifierWords(key).includes('path')) return true;
	if (isUpperKey) {
		if (!/^[A-Z][A-Z0-9_]*$/.test(key)) return false;
		if (upper === 'PROXY' || upper.startsWith('PROXY_') || upper.endsWith('_PROXY')) {
			return true;
		}
		if (upper.startsWith('PATH_') || upper.endsWith('_PATH')) return true;
		return knownEnvPrefixes.some((prefix) => upper.startsWith(prefix));
	}
	return (
		lower === 'proxy' ||
		lower.startsWith('proxy_') ||
		lower.endsWith('_proxy') ||
		lower.startsWith('path_') ||
		lower.endsWith('_path')
	);
}

/**
 * A diagnostic/logfmt field covers common structured fields and suffixes
 * (`duration_ms`, `error_type`, `http_status`, `task_id`, `trace_id`, `msg`)
 * while keeping real environment variables such as `STATUS_PATH`,
 * `PATH_TO_STATUS_FILE`, `DOCKER_HOST`, or `HOSTNAME` as env names.
 */
function isDiagnosticFieldKey(key: string): boolean {
	if (isKnownEnvName(key)) return false;
	return isDiagnosticPathKeyName(key) || hasDiagnosticKeyShape(key);
}

function isEnvKeyName(key: string): boolean {
	if (isDiagnosticFieldKey(key)) return false;
	return isKnownEnvName(key);
}

const filesystemPathSegments = new Set([
	'bin',
	'boot',
	'cache',
	'config',
	'data',
	'dev',
	'etc',
	'file',
	'files',
	'home',
	'lib',
	'lib64',
	'log',
	'logs',
	'media',
	'mnt',
	'opt',
	'private',
	'proc',
	'root',
	'run',
	'sbin',
	'secret',
	'secrets',
	'srv',
	'sys',
	'temp',
	'tmp',
	'usr',
	'var',
	'workspace'
]);

const webAssetExtensions = new Set([
	'css',
	'gif',
	'htm',
	'html',
	'ico',
	'jpeg',
	'jpg',
	'js',
	'json',
	'map',
	'mjs',
	'png',
	'svg',
	'webp',
	'woff',
	'woff2'
]);

function unwrapPathValue(value: string): string {
	let trimmed = value.trim();
	if (
		(trimmed.startsWith('"') && trimmed.endsWith('"')) ||
		(trimmed.startsWith("'") && trimmed.endsWith("'"))
	) {
		trimmed = trimmed.slice(1, -1);
	}
	return trimmed;
}

function pathHasFilesystemIndicators(pathValue: string): boolean {
	if (!pathValue.startsWith('/')) return false;
	const segments = pathValue
		.split(/[/?#]/)
		.slice(1)
		.map((segment) => segment.toLowerCase())
		.filter(Boolean);
	if (segments.some((segment) => filesystemPathSegments.has(segment))) return true;
	const last = segments[segments.length - 1] ?? '';
	const extension = /\.([a-z0-9]{1,8})$/.exec(last)?.[1];
	return extension !== undefined && !webAssetExtensions.has(extension);
}

function lineHasHttpRequestContext(text: string): boolean {
	if (
		/\b(?:method|host|request_id|http_status|duration_ms|level|error_type|task_id|trace_id|msg)\s*[:=]/i.test(
			text
		)
	) {
		return true;
	}
	if (/\b(?:status|status_code|http_status)\s*[:=]\s*["']?[1-5]\d{2}\b/i.test(text)) {
		return true;
	}
	return /(?:^|\s)["']?[1-5]\d{2}["']?(?:\s|$)/.test(text);
}

/**
 * Classify a path value using filesystem indicators and HTTP request context
 * rather than a fixed route-name allowlist.
 */
function looksLikeRequestRoutePath(value: string, contextText = ''): boolean {
	const trimmed = unwrapPathValue(value);
	if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return false;
	if (pathHasFilesystemIndicators(trimmed)) return false;
	if (lineHasHttpRequestContext(contextText)) return true;
	// Versioned API routes are structurally route-like even without siblings.
	if (/^\/(?:api\/)?v\d+(?:\.\d+)?(?:\/|$)/i.test(trimmed)) return true;
	const lastSegment = trimmed.split(/[/?#]/).filter(Boolean).pop()?.toLowerCase() ?? '';
	const extension = /\.([a-z0-9]{1,8})$/.exec(lastSegment)?.[1];
	return extension !== undefined && webAssetExtensions.has(extension);
}

function stripInlineComment(line: string): string {
	let quote: string | null = null;
	let escaped = false;
	for (let i = 0; i < line.length; i += 1) {
		const ch = line[i];
		if (quote) {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				continue;
			}
			if (ch === quote) {
				if (quote === "'" && line[i + 1] === "'") {
					i += 1;
					continue;
				}
				quote = null;
			}
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			quote = ch;
			continue;
		}
		if (ch === '#' && (i === 0 || /\s/.test(line[i - 1]))) {
			return line.slice(0, i);
		}
	}
	return line;
}

function stripListMarker(text: string): string {
	return text.replace(/^[ \t]*[-*][ \t]+/, '');
}

function splitAssignmentTokens(text: string): string[] {
	const tokens: string[] = [];
	let current = '';
	let quote: string | null = null;
	let escaped = false;
	for (let i = 0; i < text.length; i += 1) {
		const ch = text[i];
		if (quote) {
			current += ch;
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				continue;
			}
			if (ch === quote) {
				if (quote === "'" && text[i + 1] === "'") {
					current += text[i + 1];
					i += 1;
					continue;
				}
				quote = null;
			}
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			quote = ch;
			current += ch;
			continue;
		}
		if (ch === ' ' || ch === '\t') {
			if (current) {
				tokens.push(current);
				current = '';
			}
			continue;
		}
		current += ch;
	}
	if (current) tokens.push(current);
	return tokens;
}

function isEnvAssignmentSequence(text: string): boolean {
	const cleaned = stripListMarker(stripInlineComment(text)).trim();
	if (!cleaned) return false;
	const tokens = splitAssignmentTokens(cleaned);
	if (tokens.length === 0) return false;
	let hasStrongEnvKey = false;
	let hasAmbiguousLowerEnv = false;
	let hasDiagnosticKey = false;
	for (const token of tokens) {
		const match = token.match(/^(["']?)([A-Za-z_][A-Za-z0-9_]*)\1=(.*)$/);
		if (!match) return false;
		const key = match[2];
		const value = match[3];
		if (isDiagnosticFieldKey(key)) {
			hasDiagnosticKey = true;
			continue;
		}
		if (!isEnvKeyName(key)) continue;
		const isUpperKey = key === key.toUpperCase() && /[A-Z]/.test(key);
		const lower = key.toLowerCase();
		if (!isUpperKey && lower === 'path') {
			// Lowercase `path` is request/route context when HTTP evidence or
			// route shape is present, otherwise a filesystem env dump.
			if (looksLikeRequestRoutePath(value, cleaned)) {
				hasDiagnosticKey = true;
			} else {
				hasStrongEnvKey = true;
			}
			continue;
		}
		if (!isUpperKey && (lower === 'user' || lower === 'username' || lower === 'hostname')) {
			hasAmbiguousLowerEnv = true;
			continue;
		}
		hasStrongEnvKey = true;
	}
	if (hasStrongEnvKey) return true;
	return hasAmbiguousLowerEnv && !hasDiagnosticKey;
}

function isColonEnvAssignment(text: string, nextLine = ''): boolean {
	const cleaned = stripListMarker(stripInlineComment(text)).trim();
	if (!cleaned) return false;
	const match = cleaned.match(/^(["']?)([A-Za-z_][A-Za-z0-9_]*)\1[ \t]*:[ \t]*(.+)$/);
	if (!match) return false;
	const key = match[2];
	const value = match[3].trim();
	if (!value) return false;
	if (isDiagnosticFieldKey(key)) return false;
	if (!isEnvKeyName(key)) return false;
	const upper = key.toUpperCase();
	const isUpperKey = key === upper && /[A-Z]/.test(key);
	const contextText = `${cleaned}\n${nextLine}`;
	if (
		!isUpperKey &&
		key.toLowerCase() === 'path' &&
		looksLikeRequestRoutePath(value, contextText)
	) {
		return false;
	}
	if (isUpperKey) return true;
	return !/\s/.test(value);
}

const sensitiveIdentifierWords = new Set([
	'password',
	'passwords',
	'passwd',
	'secret',
	'secrets',
	'token',
	'tokens',
	'credential',
	'credentials',
	'cookie',
	'cookies',
	'authorization',
	'authorizations',
	'session',
	'sessions'
]);

const sensitiveKeyPairs: Array<[string, string]> = [
	['api', 'key'],
	['api', 'keys'],
	['access', 'key'],
	['access', 'keys'],
	['private', 'key'],
	['private', 'keys'],
	['secret', 'key'],
	['secret', 'keys'],
	['auth', 'key'],
	['auth', 'keys']
];

const counterMetricWords = new Set([
	'count',
	'counts',
	'limit',
	'limits',
	'length',
	'len',
	'size',
	'total',
	'usage',
	'num',
	'number',
	'max',
	'min',
	'remaining',
	'ttl',
	'used',
	'input',
	'output',
	'prompt',
	'completion',
	'metric',
	'metrics',
	'rate',
	'average',
	'avg'
]);

function splitIdentifierWords(value: string): string[] {
	return value
		.replace(/([a-z0-9])([A-Z])/g, '$1 $2')
		.replace(/([A-Z]+)([A-Z][a-z])/g, '$1 $2')
		.toLowerCase()
		.split(/[^a-z0-9]+/)
		.filter(Boolean);
}

function isSensitiveIdentifier(name: string): boolean {
	const words = splitIdentifierWords(name);
	if (words.length === 0) return false;
	for (let i = 0; i < words.length; i += 1) {
		const word = words[i];
		if (!sensitiveIdentifierWords.has(word)) continue;
		const previous = words[i - 1] ?? '';
		const next = words[i + 1] ?? '';
		// Only plural token counts are metric-exempt (`prompt_tokens`,
		// `tokens_used`, `max_tokens`). Singular `token` remains a credential
		// except for the established `token_count` counter field.
		if (word === 'tokens' && (counterMetricWords.has(previous) || counterMetricWords.has(next))) {
			continue;
		}
		if (word === 'token' && (next === 'count' || next === 'counts')) continue;
		return true;
	}
	for (let i = 0; i < words.length - 1; i += 1) {
		const isPair = sensitiveKeyPairs.some(
			([first, second]) => words[i] === first && words[i + 1] === second
		);
		if (!isPair) continue;
		// Only plural key-pair metrics (`max_api_keys`, `api_keys_max`) are
		// exempt. Singular key pairs (`input_api_key`, `api_key_input`) are
		// credentials regardless of metric qualifiers.
		if (
			words[i + 1] === 'keys' &&
			(counterMetricWords.has(words[i - 1] ?? '') ||
				counterMetricWords.has(words[i + 2] ?? ''))
		) {
			continue;
		}
		return true;
	}
	return false;
}

function isSensitiveDiagnosticKey(key: string): boolean {
	return isSensitiveIdentifier(key);
}

function isSensitiveCliFlag(name: string): boolean {
	return isSensitiveIdentifier(name);
}

interface SensitiveValueRedaction {
	end: number;
	replacement: string;
}

interface KeyAssignmentMatch {
	key: string;
	valueStart: number;
	separator: ':' | '=';
	spaced: boolean;
}

interface CliFlagMatch {
	valueStart: number;
	spaced: boolean;
}

interface ValueRedactionContext {
	spaced: boolean;
	allowSiblingFlag?: boolean;
	allowSiblingAssignment?: boolean;
}

function isDiagnosticKeyChar(ch: string | undefined): boolean {
	return ch !== undefined && /[A-Za-z0-9_.-]/.test(ch);
}

const jsonSimpleEscapes: Record<string, string> = {
	'"': '"',
	'\\': '\\',
	'/': '/',
	b: '\b',
	f: '\f',
	n: '\n',
	r: '\r',
	t: '\t'
};

function readQuotedStringAt(
	text: string,
	start: number
): { content: string; end: number } | null {
	const quote = text[start];
	if (quote !== '"' && quote !== "'") return null;
	let i = start + 1;
	let content = '';
	while (i < text.length) {
		const ch = text[i];
		if (ch === '\n') return null;
		if (ch === '\\') {
			if (i + 1 >= text.length || text[i + 1] === '\n') return null;
			const next = text[i + 1];
			if (next === 'u') {
				const hex = text.slice(i + 2, i + 6);
				if (/^[0-9a-fA-F]{4}$/.test(hex)) {
					const codeUnit = parseInt(hex, 16);
					if (codeUnit >= 0xd800 && codeUnit <= 0xdbff) {
						const lowEscape = text.slice(i + 6, i + 12);
						if (/^\\u[dD][c-fC-F][0-9a-fA-F]{2}$/.test(lowEscape)) {
							const low = parseInt(lowEscape.slice(2), 16);
							const combined =
								0x10000 + ((codeUnit - 0xd800) << 10) + (low - 0xdc00);
							content += String.fromCodePoint(combined);
							i += 12;
							continue;
						}
					}
					content += String.fromCharCode(codeUnit);
					i += 6;
					continue;
				}
			}
			content += jsonSimpleEscapes[next] ?? next;
			i += 2;
			continue;
		}
		if (ch === quote) {
			if (quote === "'" && text[i + 1] === "'") {
				content += "'";
				i += 2;
				continue;
			}
			return { content, end: i + 1 };
		}
		content += ch;
		i += 1;
	}
	return null;
}

function matchKeyAssignmentAt(text: string, index: number): KeyAssignmentMatch | null {
	const first = text[index];
	let key: string;
	let pos: number;
	if (first === '"' || first === "'") {
		if (index > 0 && isDiagnosticKeyChar(text[index - 1])) return null;
		const quoted = readQuotedStringAt(text, index);
		if (!quoted || quoted.content.length === 0 || quoted.content.length > 128) return null;
		key = quoted.content;
		pos = quoted.end;
	} else {
		if (first === '-' || !isDiagnosticKeyChar(first)) return null;
		if (index > 0 && isDiagnosticKeyChar(text[index - 1])) return null;
		let j = index + 1;
		while (j < text.length) {
			if (isDiagnosticKeyChar(text[j])) {
				j += 1;
				continue;
			}
			if (text[j] === '[') {
				const indexed = /^\[[^\]\r\n]*\]/.exec(text.slice(j));
				if (indexed) {
					j += indexed[0].length;
					continue;
				}
			}
			break;
		}
		key = text.slice(index, j);
		if (!/[A-Za-z0-9]/.test(key)) return null;
		pos = j;
	}
	let separatorIndex = pos;
	while (
		separatorIndex < text.length &&
		(text[separatorIndex] === ' ' || text[separatorIndex] === '\t')
	) {
		separatorIndex += 1;
	}
	const separator = text[separatorIndex];
	if (separator !== ':' && separator !== '=') return null;
	const afterSeparator = separatorIndex + 1;
	let valueStart = afterSeparator;
	while (
		valueStart < text.length &&
		(text[valueStart] === ' ' || text[valueStart] === '\t')
	) {
		valueStart += 1;
	}
	return {
		key,
		valueStart,
		separator,
		spaced: valueStart > afterSeparator
	};
}

function looksLikeCliFlagAt(text: string, index: number): boolean {
	if (text[index] !== '-') return false;
	let pos = index + 1;
	if (text[pos] === '-') pos += 1;
	return /[A-Za-z]/.test(text[pos] ?? '');
}

function readKeyTokenAt(text: string, index: number): { key: string; end: number } | null {
	const first = text[index];
	if (first === '"' || first === "'") {
		const quoted = readQuotedStringAt(text, index);
		if (!quoted) return null;
		return { key: quoted.content, end: quoted.end };
	}
	const match = /^[A-Za-z_][A-Za-z0-9_.-]*/.exec(text.slice(index));
	if (!match) return null;
	return { key: match[0], end: index + match[0].length };
}

function readAssignmentSeparatorAfter(
	text: string,
	index: number
): { separator: ':' | '='; separatorIndex: number } | null {
	let pos = index;
	while (text[pos] === ' ' || text[pos] === '\t') pos += 1;
	const separator = text[pos];
	if (separator !== '=' && separator !== ':') return null;
	// Avoid mistaking URL schemes (`http://...`) for `key:` diagnostic siblings.
	if (separator === ':' && text[pos + 1] === '/') return null;
	return { separator, separatorIndex: pos };
}

function startsWithKnownDiagnosticAssignment(text: string): boolean {
	const trimmed = text.trimStart();
	const keyToken = readKeyTokenAt(trimmed, 0);
	if (!keyToken) return false;
	const separator = readAssignmentSeparatorAfter(trimmed, keyToken.end);
	if (!separator) return false;
	return isDiagnosticFieldKey(keyToken.key);
}

/**
 * Absent-value sibling protection only recognizes a diagnostic assignment
 * (`status=ok`, `status : ok`, `"status": "ok"`) or CLI flag. Unknown keys
 * such as `admin:hunter2` or `dXNlcjpwYXNz==` are credential material, not
 * siblings.
 */
function looksLikeSiblingAssignmentAt(text: string, index: number): boolean {
	const keyToken = readKeyTokenAt(text, index);
	if (!keyToken) return false;
	if (!readAssignmentSeparatorAfter(text, keyToken.end)) return false;
	return isDiagnosticFieldKey(keyToken.key);
}

function matchCliFlagAt(text: string, index: number): CliFlagMatch | null {
	if (text[index] !== '-') return null;
	if (index > 0 && /[A-Za-z0-9_-]/.test(text[index - 1])) return null;
	let pos = index + 1;
	if (text[pos] === '-') pos += 1;
	if (text[pos] === '-' || !/[A-Za-z]/.test(text[pos] ?? '')) return null;
	const nameStart = pos;
	while (pos < text.length && /[A-Za-z0-9_-]/.test(text[pos])) pos += 1;
	while (text[pos] === '[') {
		const indexed = /^\[[^\]\r\n]*\]/.exec(text.slice(pos));
		if (!indexed) break;
		pos += indexed[0].length;
	}
	const flagName = text.slice(nameStart, pos);
	if (!isSensitiveCliFlag(flagName)) return null;
	let spaced = false;
	if (text[pos] === '=') {
		pos += 1;
	} else if (text[pos] === ' ' || text[pos] === '\t') {
		spaced = true;
	} else {
		return null;
	}
	while (pos < text.length && (text[pos] === ' ' || text[pos] === '\t')) {
		spaced = true;
		pos += 1;
	}
	return { valueStart: pos, spaced };
}

function findMatchingWrapperClose(
	text: string,
	openIndex: number,
	openChar: string,
	closeChar: string
): number {
	if (text[openIndex] !== openChar) return -1;
	let depth = 1;
	let quote: string | null = null;
	let escaped = false;
	for (let i = openIndex + 1; i < text.length; i += 1) {
		const ch = text[i];
		if (quote) {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				continue;
			}
			if (ch === quote) {
				if (quote === "'" && text[i + 1] === "'") {
					i += 1;
					continue;
				}
				quote = null;
			}
			continue;
		}
		if (ch === '"' || ch === "'") {
			quote = ch;
			continue;
		}
		if (ch === openChar) depth += 1;
		else if (ch === closeChar) {
			depth -= 1;
			if (depth === 0) return i;
		}
	}
	// An unmatched quote inside a wrapper must not hide the closing delimiter
	// (e.g. `password=(a"b)`); retry by balancing delimiters on their own.
	const lineEndIndex = text.indexOf('\n', openIndex + 1);
	const fallbackLimit = lineEndIndex === -1 ? text.length : lineEndIndex;
	depth = 1;
	for (let i = openIndex + 1; i < fallbackLimit; i += 1) {
		const ch = text[i];
		if (ch === openChar) depth += 1;
		else if (ch === closeChar) {
			depth -= 1;
			if (depth === 0) return i;
		}
	}
	return -1;
}

function findQuotePositionsOnLine(
	text: string,
	lineStart: number,
	lineEnd: number,
	quote: string
): number[] {
	const positions: number[] = [];
	let escaped = false;
	for (let i = lineStart; i < lineEnd; i += 1) {
		const ch = text[i];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === '\\' && quote !== "'") {
			escaped = true;
			continue;
		}
		if (ch === quote) {
			if (quote === "'" && text[i + 1] === "'") {
				i += 1;
				continue;
			}
			positions.push(i);
		}
	}
	return positions;
}

function isPlausibleClosingQuoteAfter(
	text: string,
	closeIndex: number,
	lineEnd: number
): boolean {
	let pos = closeIndex + 1;
	if (pos >= lineEnd) return true;
	const ch = text[pos];
	if (ch === ' ' || ch === '\t' || ch === '\r') {
		while (pos < lineEnd && (text[pos] === ' ' || text[pos] === '\t' || text[pos] === '\r')) {
			pos += 1;
		}
		if (pos >= lineEnd) return true;
		const rest = text.slice(pos, lineEnd);
		if (rest.startsWith('#')) return true;
		if (looksLikeCliFlagAt(rest, 0)) return true;
		// A sibling assignment after the closing delimiter is strong evidence
		// that the quote terminated the credential token.
		const keyToken = readKeyTokenAt(rest, 0);
		if (keyToken && readAssignmentSeparatorAfter(rest, keyToken.end)) return true;
		return false;
	}
	return '&,;)}].:!?'.includes(ch);
}

/**
 * Find a plausible closing quote for a credential value. A same-line close is
 * always accepted. Cross-line continuation is accepted only when a continuation
 * line contains a quote that plausibly ends the token (end of line or before a
 * sibling assignment/CLI flag/delimiter). Diagnostic assignments and prose with
 * non-terminating quotes stop the scan so following lines are preserved.
 */
function findSafeClosingQuoteIndex(text: string, openIndex: number, quote: string): number {
	let escaped = false;
	for (let i = openIndex + 1; i < text.length; i += 1) {
		const ch = text[i];
		if (ch === '\n' || ch === '\r') break;
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === '\\' && quote !== "'") {
			escaped = true;
			continue;
		}
		if (ch === quote) {
			if (quote === "'" && text[i + 1] === "'") {
				i += 1;
				continue;
			}
			return i;
		}
	}

	let lineStart = text.indexOf('\n', openIndex + 1);
	if (lineStart === -1) return -1;
	lineStart += 1;
	while (lineStart <= text.length) {
		let lineEnd = text.indexOf('\n', lineStart);
		if (lineEnd === -1) lineEnd = text.length;
		const line = text.slice(lineStart, lineEnd);
		if (line.trim().length > 0 && startsWithKnownDiagnosticAssignment(line)) {
			return -1;
		}
		const positions = findQuotePositionsOnLine(text, lineStart, lineEnd, quote);
		if (positions.length > 0) {
			// Multi-word credentials (`correct horse battery staple"`,
			// `  secret part"`) are valid continuations. Natural-language prose
			// that embeds a quoted term (`failed to parse "vm" status=ok`) has
			// multiple quotes with words before the opening quote and is not a
			// credential continuation.
			const prefixBeforeQuote = text.slice(lineStart, positions[0]).trimStart();
			// Prose with an inline quoted term (`failed to parse "vm" ...`) has
			// an even number of quotes (a balanced pair). A credential ending in
			// its closing quote has an odd count, even with interior quote pairs.
			if (positions.length % 2 === 0 && /\s/.test(prefixBeforeQuote)) return -1;
			for (const closeIndex of positions) {
				if (isPlausibleClosingQuoteAfter(text, closeIndex, lineEnd)) return closeIndex;
			}
			// A continuation line with quotes that do not terminate the value
			// (e.g. `failed to parse "vm" config`) is diagnostic text.
			return -1;
		}
		if (lineEnd >= text.length) break;
		lineStart = lineEnd + 1;
	}
	return -1;
}

function findEmbeddedQuoteEnd(text: string, openIndex: number, quote: string): number {
	let escaped = false;
	for (let i = openIndex + 1; i < text.length; i += 1) {
		const ch = text[i];
		if (ch === '\n' || ch === '\r') return -1;
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === '\\' && quote !== "'") {
			escaped = true;
			continue;
		}
		if (ch === quote) {
			if (quote === "'" && text[i + 1] === "'") {
				i += 1;
				continue;
			}
			return i;
		}
	}
	return -1;
}

function findUnmatchedEmbeddedTokenEnd(text: string, openIndex: number): number {
	const siblingBoundary = (index: number): number => {
		// Preserve the whitespace separating the credential token from the
		// following sibling/flag (`status=ok`, `--verbose`).
		let boundary = index;
		while (
			boundary > openIndex + 1 &&
			(text[boundary - 1] === ' ' || text[boundary - 1] === '\t')
		) {
			boundary -= 1;
		}
		return boundary;
	};
	let i = openIndex + 1;
	while (i < text.length) {
		const ch = text[i];
		if (ch === '\n' || ch === '\r') return i;
		if ('&,;)}]'.includes(ch)) {
			// Keep a separator before a following sibling/flag
			// (`abc"def&status=ok`, `abc"def)status=ok`), while absorbing a
			// credential suffix after an unmatched closing delimiter
			// (`abc"def)ghi`).
			const next = text[i + 1];
			if (next === undefined || /\s/.test(next) || '&,;)}]'.includes(next)) {
				return i;
			}
			if (looksLikeCliFlagAt(text, i + 1) || looksLikeSiblingAssignmentAt(text, i + 1)) {
				return i;
			}
			i += 1;
			continue;
		}
		const atTokenStart =
			i === openIndex + 1 || text[i - 1] === ' ' || text[i - 1] === '\t';
		if (atTokenStart) {
			if (looksLikeCliFlagAt(text, i) || looksLikeSiblingAssignmentAt(text, i)) {
				return siblingBoundary(i);
			}
		}
		i += 1;
	}
	return i;
}

function findValueTokenEnd(text: string, start: number): number {
	let i = start;
	const closers: string[] = [];
	while (i < text.length) {
		const ch = text[i];
		if (/\s/.test(ch) || ch === '&' || ch === ',' || ch === ';') break;
		if (ch === '"' || ch === "'" || ch === '`') {
			// Embedded quoted/backtick segments ignore spaces and separators
			// until their closing delimiter, then continue consuming any
			// trailing suffix in the same credential token.
			const closeIndex = findEmbeddedQuoteEnd(text, i, ch);
			if (closeIndex !== -1) {
				i = closeIndex + 1;
				continue;
			}
			// An unmatched quote immediately before a structural delimiter or
			// end of token closes an enclosing string/object (`"secret"`,
			// `{"k":"v"}`) and must be preserved.
			const next = text[i + 1];
			if (
				next === undefined ||
				next === '\n' ||
				next === '\r' ||
				'&,;)}].:!?'.includes(next)
			) {
				break;
			}
			const crossLineClose = findSafeClosingQuoteIndex(text, i, ch);
			if (crossLineClose !== -1) {
				i = crossLineClose + 1;
				continue;
			}
			// Unterminated embedded quote/backtick: consume the credential
			// suffix up to the next recognizable sibling boundary rather than
			// stopping at whitespace.
			return findUnmatchedEmbeddedTokenEnd(text, i);
		}
		if (ch === '(' || ch === '[' || ch === '{') {
			closers.push(ch === '(' ? ')' : ch === '[' ? ']' : '}');
			i += 1;
			continue;
		}
		if (ch === ')' || ch === ']' || ch === '}') {
			if (closers.length > 0 && closers[closers.length - 1] === ch) {
				closers.pop();
				i += 1;
				continue;
			}
			break;
		}
		i += 1;
	}
	return i;
}

/**
 * Consume a sensitive assignment's value while preserving quotes, wrappers,
 * and trailing delimiters/punctuation (`password=(hunter2)` ->
 * `password=([redacted])`). Embedded quoted/wrapped suffixes are consumed with
 * the credential token; top-level whitespace, `&`, `,`, `;`, and structural
 * closing delimiters remain sibling boundaries.
 */
function redactSensitiveValue(
	text: string,
	valueStart: number,
	context: ValueRedactionContext
): SensitiveValueRedaction | null {
	if (valueStart >= text.length) return null;
	const first = text[valueStart];
	if (first === '\n' || first === '\r' || first === ' ' || first === '\t') return null;
	if (first === '#' && context.spaced) return null;
	if (context.allowSiblingFlag && looksLikeCliFlagAt(text, valueStart)) return null;
	if (context.allowSiblingAssignment && looksLikeSiblingAssignmentAt(text, valueStart)) {
		return null;
	}

	if (first === '"' || first === "'" || first === '`') {
		const closeIndex = findSafeClosingQuoteIndex(text, valueStart, first);
		if (closeIndex !== -1) {
			const end = findValueTokenEnd(text, closeIndex + 1);
			return { end, replacement: `${first}[redacted]${first}` };
		}
		const lineBreak = text.slice(valueStart).search(/[\r\n]/);
		const end = lineBreak === -1 ? text.length : valueStart + lineBreak;
		return { end, replacement: `${first}[redacted]` };
	}

	if (first === '{' || first === '[') {
		const closeIndex = findMatchingStructuredClose(text, valueStart);
		if (closeIndex !== -1) {
			const end = findValueTokenEnd(text, closeIndex + 1);
			return { end, replacement: '[redacted]' };
		}
	}

	if (first === '(') {
		const closeIndex = findMatchingWrapperClose(text, valueStart, '(', ')');
		if (closeIndex !== -1) {
			const end = findValueTokenEnd(text, closeIndex + 1);
			return { end, replacement: '([redacted])' };
		}
	}

	const end = findValueTokenEnd(text, valueStart);
	if (end === valueStart) return null;
	const token = text.slice(valueStart, end);
	// Preserve leading opening delimiters such as `(` in unmatched wrappers.
	const leading = token.match(/^[([{]+/)?.[0] ?? '';
	return { end, replacement: `${leading}[redacted]` };
}

/**
 * Redact sensitive key/value assignments and CLI flags at any nesting depth
 * in JSON/object/list payloads and free-form diagnostics. Scanning advances
 * character by character so keys after separators, prefixes, newlines, and
 * quoted string text are never skipped, while replacements never re-enter
 * already-redacted values.
 */
function redactAssignments(text: string): string {
	let result = '';
	let lastEmit = 0;
	let i = 0;
	while (i < text.length) {
		const cli = matchCliFlagAt(text, i);
		if (cli) {
			const redaction = redactSensitiveValue(text, cli.valueStart, {
				spaced: cli.spaced,
				allowSiblingFlag: cli.spaced,
				allowSiblingAssignment: cli.spaced
			});
			if (redaction) {
				result += text.slice(lastEmit, cli.valueStart) + redaction.replacement;
				lastEmit = redaction.end;
				i = redaction.end;
				continue;
			}
		}
		const assignment = matchKeyAssignmentAt(text, i);
		if (assignment && isSensitiveDiagnosticKey(assignment.key)) {
			// HTTP Authorization headers can carry arbitrary schemes/parameters
			// (`Token ...`, `Digest username=..., response="..."`, colon-bearing
			// bearer tokens) in `=`, `:` fields, and quoted-prefix values. Redact
			// the whole header value while preserving key/separator and following
			// diagnostic siblings.
			if (splitIdentifierWords(assignment.key).includes('authorization')) {
				const firstValueChar = text[assignment.valueStart];
				if (
					firstValueChar !== undefined &&
					firstValueChar !== '{' &&
					firstValueChar !== '['
				) {
					let end = assignment.valueStart;
					let quote: string | null = null;
					let quoteOpenedAt = -1;
					let escaped = false;
					let quotedWholeValue = false;
					const startsQuoted =
						firstValueChar === '"' ||
						firstValueChar === "'" ||
						firstValueChar === '`';
					while (end < text.length) {
						const ch = text[end];
						if (ch === '\n' || ch === '\r') break;
						if (quote) {
							if (escaped) {
								escaped = false;
								end += 1;
								continue;
							}
							if (ch === '\\' && quote !== "'") {
								escaped = true;
								end += 1;
								continue;
							}
							if (ch === quote) {
								if (quote === "'" && text[end + 1] === "'") {
									end += 2;
									continue;
								}
								quote = null;
								if (startsQuoted && quoteOpenedAt === assignment.valueStart) {
									const immediate = text[end + 1];
									let look = end + 1;
									while (look < text.length && (text[look] === ' ' || text[look] === '\t')) {
										look += 1;
									}
									const immediateBoundary =
										immediate === undefined ||
										/[\r\n,;)}\]]/.test(immediate);
									const lineEnds = look >= text.length || /[\r\n]/.test(text[look]);
									const siblingFollows =
										look > end + 1 &&
										!lineEnds &&
										(looksLikeCliFlagAt(text, look) ||
											looksLikeSiblingAssignmentAt(text, look));
									if (immediateBoundary || lineEnds || siblingFollows) {
										quotedWholeValue = true;
										end += 1;
										break;
									}
								}
							}
							end += 1;
							continue;
						}
						if (ch === '"' || ch === "'" || ch === '`') {
							quote = ch;
							quoteOpenedAt = end;
							end += 1;
							continue;
						}
						if (ch === '}') break;
						const atTokenStart =
							end === assignment.valueStart ||
							text[end - 1] === ' ' ||
							text[end - 1] === '\t' ||
							',;'.includes(text[end - 1]);
						if (
							end > assignment.valueStart &&
							atTokenStart &&
							(looksLikeCliFlagAt(text, end) ||
								looksLikeSiblingAssignmentAt(text, end))
						) {
							while (
								end > assignment.valueStart &&
								(text[end - 1] === ' ' || text[end - 1] === '\t')
							) {
								end -= 1;
							}
							break;
						}
						end += 1;
					}
					const replacement = quotedWholeValue
						? `${firstValueChar}[redacted]${firstValueChar}`
						: '[redacted]';
					result += text.slice(lastEmit, assignment.valueStart) + replacement;
					lastEmit = end;
					i = end;
					continue;
				}
			}
			const spacedEquals = assignment.separator === '=' && assignment.spaced;
			const redaction = redactSensitiveValue(text, assignment.valueStart, {
				spaced: assignment.spaced,
				allowSiblingFlag: spacedEquals,
				allowSiblingAssignment: spacedEquals
			});
			if (redaction) {
				result += text.slice(lastEmit, assignment.valueStart) + redaction.replacement;
				lastEmit = redaction.end;
				i = redaction.end;
				continue;
			}
		}
		i += 1;
	}
	return result + text.slice(lastEmit);
}

/**
 * Redact credential-like values and raw environment dumps from a journaled
 * diagnostic while preserving all non-sensitive message text (including line
 * breaks and length) so the rest of the message remains complete and copyable.
 */
export function sanitizeDiagnosticText(value: unknown): string | null {
	if (typeof value !== 'string') return null;
	// Preserve leading indentation during line-based YAML/env processing; the
	// final result is trimmed at the end like before.
	let text = value.replace(/\u0000/g, '').replace(/\r\n/g, '\n');
	if (!text.trim()) return null;

	// Secret blocks and inline authorization material.
	text = text.replace(
		/-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/gi,
		'[redacted private key]'
	);
	text = text.replace(
		/\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=:-]+/gi,
		'$1 [redacted]'
	);
	text = text.replace(
		/\b([a-z][a-z0-9+.-]*:\/\/)([^/\s:@]+):([^/\s@]+)@/gi,
		'$1[redacted]@'
	);

	// Structured/JSON environment objects and arrays, including quoted JSON
	// keys, Kubernetes flow lists (`env: [{name: ...}]`), JSON-style
	// `"env": [...]`, and multiline values.
	text = redactStructuredEnvAssignments(text);
	// Unlabelled JSON objects that are clearly process-environment dumps.
	text = text.replace(
		/\{[^{}]*(?:["'](?:PATH|HOME|USER|SHELL|PWD|LANG|TERM|HOSTNAME|LD_LIBRARY_PATH)["']\s*:)[^{}]*(?:\{[^{}]*\}[^{}]*)*\}/g,
		'[redacted environment]'
	);

	const envBlockHeader =
		/^(\s*(?:[-*]\s+)?)(?:export\s+)?(?:environment_variables|environment|env_vars|env)\s*:\s*(?:#.*)?$/i;
	// Explicitly prefixed environment assignments, e.g. `env PATH=/...`,
	// `environment=PATH=...`, `export PATH=...`, `- env: PATH=...`.
	const envPrefixedAssignment =
		/^\s*(?:[-*]\s+)?(?:export\s+)?(?:environment_variables|environment|env_vars|env)\s*(?:[:=]\s*|\s+)(?:[-*]\s+)?[A-Za-z_][A-Za-z0-9_]*\s*[:=]/i;
	const exportAssignment = /^\s*export\s+[A-Za-z_][A-Za-z0-9_]*\s*[:=]/;
	const yamlSequenceLine = /^\s*[-*](?:\s|$)/;
	const blockScalarHeader =
		/^(([ \t]*(?:[-*][ \t]+)?)(?:(?:&[^ \t#]+|![^ \t#]+)[ \t]+)*("(?:[^"\\\n]|\\.)*"|'(?:''|\\.|[^'\n])*'|[A-Za-z_][A-Za-z0-9_.-]*)[ \t]*:)[ \t]*(?:(?:&[^ \t#]+|![^ \t#]+)[ \t]+)*([|>][0-9+-]*)[ \t]*(?:#.*)?$/;
	const lines = text.split('\n');
	const sanitizedLines: string[] = [];
	let envBlockIndent: number | null = null;
	let secretBlockIndent: number | null = null;

	for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
		const line = lines[lineIndex];
		const indent = line.match(/^(\s*)/)?.[1].length ?? 0;

		if (secretBlockIndent !== null) {
			if (line.trim() === '') continue;
			if (indent > secretBlockIndent) continue;
			secretBlockIndent = null;
		}

		if (envBlockIndent !== null) {
			// Blank lines can occur inside a YAML environment map/list; they do
			// not end the block, but are preserved for readability.
			if (line.trim() === '') {
				sanitizedLines.push(line);
				continue;
			}
			// Accept indented entries (including Kubernetes `env:` maps with
			// `- name:`/`value:` pairs) and same-indent YAML sequence entries
			// (`environment:\n- PATH: ...`).
			if (
				indent > envBlockIndent ||
				(indent === envBlockIndent && yamlSequenceLine.test(line))
			) {
				sanitizedLines.push('[redacted environment entry]');
				continue;
			}
			envBlockIndent = null;
		}

		const header = line.match(envBlockHeader);
		if (header) {
			// Use the key-column indent (including any leading list dash) so a
			// sibling Kubernetes list item at the outer indent ends the block.
			envBlockIndent = header[1].length;
			sanitizedLines.push(`${line.slice(0, indent)}[redacted environment]`);
			continue;
		}

		// YAML block scalars (`password: |`, `password: >-`, with optional
		// anchors/tags) carry their value on subsequent indented lines. Decode
		// quoted keys (including `\uXXXX` escapes) before sensitivity checks.
		const blockHeader = line.match(blockScalarHeader);
		if (blockHeader) {
			const rawKey = blockHeader[3];
			let key = rawKey;
			if (rawKey.startsWith('"') || rawKey.startsWith("'")) {
				const quoted = readQuotedStringAt(rawKey, 0);
				key = quoted ? quoted.content : rawKey.slice(1, -1);
			}
			if (key && isSensitiveDiagnosticKey(key)) {
				// Use the key-column indent (including any leading list dash)
				// so list-item siblings at the key indent end the block.
				secretBlockIndent = blockHeader[2].length;
				sanitizedLines.push(`${blockHeader[1]} [redacted]`);
				continue;
			}
		}

		// Raw environment-dump lines only: explicit env prefixes, exports, or
		// assignments whose key is an env-style/proxy/path variable (using `=`
		// or YAML `:`). Ordinary diagnostic `code=... status=... retry=...` and
		// `code: ... status: ... retry: ...` lines pass through.
		const isEnvDumpLine =
			envPrefixedAssignment.test(line) ||
			exportAssignment.test(line) ||
			isEnvAssignmentSequence(line) ||
			isColonEnvAssignment(line, lines[lineIndex + 1] ?? '');
		if (isEnvDumpLine) {
			sanitizedLines.push('[redacted environment entry]');
			continue;
		}

		sanitizedLines.push(line);
	}
	text = sanitizedLines.join('\n');
	text = redactAssignments(text);

	// Collapse huge runs of redacted environment lines to keep a dump bounded
	// while leaving the surrounding diagnostic intact.
	text = text.replace(
		/(?:\[redacted environment entry\]\n?){3,}/g,
		'[redacted environment dump]\n'
	);

	const trimmed = text.trim();
	return trimmed.length > 0 ? trimmed : null;
}

function sanitizeNullable(value: unknown): string | null {
	if (value === null || value === undefined) return null;
	return sanitizeDiagnosticText(value);
}

function readRelatedEvents(raw: Record<string, unknown>): TaskRelatedEvent[] {
	const candidate = Array.isArray(raw.related_events)
		? raw.related_events
		: Array.isArray(raw.events)
			? raw.events
			: null;
	if (!candidate) return [];

	const events: TaskRelatedEvent[] = [];
	for (const entry of candidate) {
		if (!isRecord(entry)) continue;
		const message = sanitizeDiagnosticText(
			entry.message ?? entry.summary ?? entry.detail ?? entry.description
		);
		const type = readString(entry, 'type') || readString(entry, 'event_type');
		if (!message && !type) continue;
		const occurredUnix = readTime(entry, 'occurred_unix_ms') ?? readTime(entry, 'event_unix_ms');
		const occurredIso =
			readString(entry, 'occurred_at') ||
			readString(entry, 'timestamp') ||
			(occurredUnix !== null ? new Date(occurredUnix).toISOString() : null);
		events.push({
			event_id: readString(entry, 'event_id') || readString(entry, 'id'),
			type: type || 'event',
			severity: readString(entry, 'severity') || 'info',
			message: message ?? '',
			occurred_at: occurredIso,
			occurred_unix_ms:
				occurredUnix ?? (occurredIso ? normalizeDateMs(occurredIso) : null)
		});
		if (events.length >= MAX_RELATED_EVENTS) break;
	}
	return events;
}

function normalizeDateMs(value: string): number | null {
	const parsed = Date.parse(value);
	return Number.isFinite(parsed) ? parsed : null;
}

function normalizeTaskRecord(raw: unknown): TaskDetail | null {
	if (!isRecord(raw)) return null;
	const taskId = readString(raw, 'task_id');
	if (!taskId) return null;

	const resourceKind = readString(raw, 'resource_kind');
	const resourceId = readString(raw, 'resource_id');
	const resourceName = readString(raw, 'resource_name');
	const failureSummary = sanitizeDiagnosticText(raw.failure_summary);

	return {
		task_id: taskId,
		status: readString(raw, 'status') || 'unknown',
		operation: readString(raw, 'operation'),
		resource_kind: resourceKind,
		resource_id: resourceId,
		...(resourceName ? { resource_name: resourceName } : {}),
		actor: readString(raw, 'actor'),
		started_unix_ms: readTime(raw, 'started_unix_ms'),
		finished_unix_ms: readTime(raw, 'finished_unix_ms'),
		...(failureSummary ? { failure_summary: failureSummary } : {}),
		error_code: sanitizeNullable(raw.error_code),
		error_message: sanitizeNullable(raw.error_message),
		related_events: readRelatedEvents(raw)
	};
}

/**
 * Normalize the `/v1/tasks/get` response (`{ detail: TaskListItem }`).
 * Extra fields are intentionally dropped so no uncatalogued environment,
 * credential or internal field can leak through renderer state.
 */
export function normalizeTaskGetResponse(raw: unknown, expectedTaskId?: string): TaskDetail | null {
	if (!isRecord(raw) || !isRecord(raw.detail)) return null;
	const detail = normalizeTaskRecord(raw.detail);
	if (!detail) return null;
	if (expectedTaskId && detail.task_id !== expectedTaskId) return null;
	return detail;
}

/** Normalize a task list row into the same safe detail shape (for tray reuse). */
export function normalizeTaskListItem(raw: TaskListItem | unknown): TaskDetail | null {
	return normalizeTaskRecord(raw);
}

export function classifyTaskLoadError(error: unknown): TaskLoadErrorInfo {
	const status =
		isRecord(error) && typeof error.status === 'number'
			? error.status
			: typeof (error as { status?: unknown } | null)?.status === 'number'
				? ((error as { status: number }).status)
				: 0;

	if (status === 401 || status === 403) {
		return {
			state: 'forbidden',
			title: 'Task access forbidden',
			description: 'You do not have permission to view this task.'
		};
	}
	if (status === 404) {
		return {
			state: 'not_found',
			title: 'Task not found',
			description: 'No task with this ID is available to this account.'
		};
	}
	return {
		state: 'unavailable',
		title: 'Task details unavailable',
		description: 'The control plane could not return this task right now. Try again.'
	};
}

export function paginateRelatedEvents(
	events: TaskRelatedEvent[],
	page: number,
	pageSize = RELATED_EVENTS_PAGE_SIZE
): RelatedEventsPage {
	const size = Math.max(1, Math.floor(pageSize) || RELATED_EVENTS_PAGE_SIZE);
	const total = events.length;
	const totalPages = Math.max(1, Math.ceil(total / size));
	const safePage = Math.min(Math.max(1, Math.floor(page) || 1), totalPages);
	const start = (safePage - 1) * size;
	return {
		items: events.slice(start, start + size),
		page: safePage,
		pageSize: size,
		total,
		totalPages,
		hasPrevious: safePage > 1,
		hasNext: safePage < totalPages
	};
}

export function formatTaskTimestamp(unixMs: number | null | undefined): string {
	if (unixMs === null || unixMs === undefined || !Number.isFinite(unixMs)) {
		return 'Not recorded';
	}
	return new Intl.DateTimeFormat('en-US', {
		year: 'numeric',
		month: 'short',
		day: '2-digit',
		hour: '2-digit',
		minute: '2-digit',
		second: '2-digit',
		timeZoneName: 'short'
	}).format(new Date(unixMs));
}

export function formatTaskDuration(
	startedUnixMs: number | null | undefined,
	finishedUnixMs: number | null | undefined,
	nowMs = Date.now()
): string {
	if (startedUnixMs === null || startedUnixMs === undefined || !Number.isFinite(startedUnixMs)) {
		return 'Not recorded';
	}
	const end =
		finishedUnixMs !== null && finishedUnixMs !== undefined && Number.isFinite(finishedUnixMs)
			? finishedUnixMs
			: nowMs;
	const diff = Math.max(0, end - startedUnixMs);
	if (diff < 1000) return '< 1s';
	const seconds = Math.floor(diff / 1000);
	if (seconds < 60) return `${seconds}s`;
	const minutes = Math.floor(seconds / 60);
	const remainingSeconds = seconds % 60;
	if (minutes < 60) {
		return remainingSeconds > 0 ? `${minutes}m ${remainingSeconds}s` : `${minutes}m`;
	}
	const hours = Math.floor(minutes / 60);
	const remainingMinutes = minutes % 60;
	return remainingMinutes > 0 ? `${hours}h ${remainingMinutes}m` : `${hours}h`;
}

/** Whether a task target can use the existing canonical ResourceLink routes. */
export function canLinkTaskTarget(kind: string, id: string): boolean {
	if (!id.trim()) return false;
	const normalized = kind.trim().toLowerCase();
	return (
		normalized === 'vm' ||
		normalized === 'volume' ||
		normalized === 'network' ||
		normalized === 'node' ||
		normalized === 'host'
	);
}
