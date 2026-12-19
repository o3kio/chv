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
	'aws_region',
	'pythonpath',
	'manpath',
	'ssh_auth_sock',
	'xdg_config_home',
	'xdg_cache_home',
	'ssl_cert_file',
	'ssl_cert_dir',
	'git_index_file',
	'git_ssh_command',
	'node_path',
	'classpath',
	'virtual_env',
	'conda_prefix',
	'requests_ca_bundle',
	'curl_ca_bundle'
]);
const standardUpperEnvKeys = [
	'GOROOT',
	'GOMODCACHE',
	'GOPROXY',
	'DOTNET_ROOT',
	'RBENV_ROOT',
	'PYENV_ROOT',
	'YARN_CACHE_FOLDER',
	'YARN_GLOBAL_FOLDER',
	'DISPLAY',
	'WAYLAND_DISPLAY',
	'XAUTHORITY',
	'USERPROFILE',
	'APPDATA',
	'OLDPWD',
	'UID',
	'EUID',
	'PPID',
	'SHLVL',
	'HOSTTYPE',
	'OSTYPE',
	'MACHTYPE',
	'IFS',
	'PS0',
	'PS1',
	'PS2',
	'PS3',
	'PS4',
	'HISTFILE',
	'HISTCONTROL',
	'HISTSIZE',
	'HISTFILESIZE',
	'HISTIGNORE',
	'HISTTIMEFORMAT',
	'PROMPT_COMMAND',
	'PROMPT_DIRTRIM',
	'BASH',
	'BASHOPTS',
	'BASHPID',
	'BASH_ALIASES',
	'BASH_ARGC',
	'BASH_ARGV',
	'BASH_CMDS',
	'BASH_COMMAND',
	'BASH_ENV',
	'BASH_EXECUTION_STRING',
	'BASH_LINENO',
	'BASH_LOADABLES_PATH',
	'BASH_REMATCH',
	'BASH_SOURCE',
	'BASH_SUBSHELL',
	'BASH_VERSINFO',
	'BASH_VERSION',
	'BASH_XTRACEFD',
	'ZSH_VERSION',
	'ZSH_NAME',
	'ZSH_SUBSHELL',
	'ZSH_EVAL_CONTEXT',
	'ZSH_ARGZERO',
	'ZSH_PATCHLEVEL',
	'ZSH_SCRIPT',
	'ZSH_DEBUG',
	'ZSH_THEME',
	'ZDOTDIR',
	'SHELLOPTS',
	'RANDOM',
	'SRANDOM',
	'SECONDS',
	'EPOCHSECONDS',
	'EPOCHREALTIME',
	'LINENO',
	'PIPESTATUS',
	'FUNCNAME',
	'GROUPS',
	'OPTARG',
	'OPTIND',
	'OPTSTRING',
	'REPLY',
	'COLUMNS',
	'LINES',
	'EDITOR',
	'VISUAL',
	'PAGER',
	'TZ',
	'LOGNAME',
	'MAIL',
	'MAILPATH',
	'TMP',
	'TEMP',
	'COLORTERM',
	'LESS',
	'LESSOPEN',
	'LESSCLOSELINE',
	'LESSFLAGS',
	'LESSCHARSET',
	'LESSKEY',
	'LESSHISTFILE',
	'SESSION_MANAGER',
	'DESKTOP_SESSION',
	'DESKTOP_STARTUP_ID',
	'DBUS_SESSION_BUS_ADDRESS',
	'DBUS_SESSION_BUS_PID',
	'DBUS_SESSION_BUS_WINDOWID',
	'DBUS_STARTER_ADDRESS',
	'DBUS_STARTER_BUS_TYPE',
	'GPG_AGENT_INFO',
	'GPG_TTY',
	'LS_COLORS',
	'LC_ALL',
	'LC_COLLATE',
	'LC_CTYPE',
	'LC_MESSAGES',
	'LC_MONETARY',
	'LC_NUMERIC',
	'LC_TIME',
	'LC_PAPER',
	'LC_NAME',
	'LC_ADDRESS',
	'LC_TELEPHONE',
	'LC_MEASUREMENT',
	'LC_IDENTIFICATION',
	'LANGUAGE'
];
const knownUpperEnvKeys = new Set([
	...Array.from(knownEnvKeys, (key) => key.toUpperCase()),
	...standardUpperEnvKeys
]);
const knownEnvPrefixes = [
	'CHV_',
	'AWS_',
	'DOCKER_',
	'KUBE',
	'XDG_',
	'SSH_',
	'SSL_',
	'GIT_',
	'NODE_',
	'NPM_',
	'PIP_',
	'PYTHON',
	'CONDA_',
	'VIRTUAL_ENV',
	'REQUESTS_',
	'CURL_',
	'JAVA_',
	'MAVEN_',
	'GRADLE_',
	'CARGO_',
	'RUSTUP_'
];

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
	'ns',
	'count',
	'counts'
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
	'result',
	'count',
	'counts'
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
	const upper = key.toUpperCase();
	const isUpperKey = key === upper && /[A-Z]/.test(key);
	if (isUpperKey && knownEnvPrefixes.some((prefix) => upper.startsWith(prefix))) {
		return false;
	}
	const last = words[words.length - 1];
	if (last === 'path') {
		// Route-path diagnostics only when `path` is terminal and preceded by a
		// route/request context word (`request_path`, `route_path`, ...).
		return words
			.slice(0, -1)
			.some((word) => ['request', 'route', 'http', 'https', 'url', 'uri'].includes(word));
	}
	// Path metrics are `path_*` (`path_length`, `PATH_STATUS`). Once `path`
	// is followed by arbitrary env-style suffixes (`_TO_..._FILE_ID`, `_TYPE`,
	// `_CODE`, ...) the key is an environment variable, not a diagnostic.
	if (words[0] !== 'path' || words.length !== 2) return false;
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
	// `HOSTNAME`, `PATH`, `LD_LIBRARY_PATH`, ...). Standard shell variables
	// are uppercase-only so lowercase logfmt fields (`temp`, `seconds`,
	// `lines`, `groups`, `random`, `editor`, `tz`) remain diagnostics.
	if (knownEnvKeys.has(lower)) return true;
	if (isUpperKey && knownUpperEnvKeys.has(upper)) return true;
	const words = splitIdentifierWords(key);
	const identifierValid = isUpperKey
		? /^[A-Z][A-Z0-9_]*$/.test(key)
		: /^[a-z][a-z0-9_]*$/.test(key);
	// Route/metric path keys are diagnostics; any other path-bearing key
	// (`PATH_TO_STATUS_FILE_ID`, `STATUS_PATH_CODE`, `ENDPOINT_PATH_TYPE`,
	// `AWS_REQUEST_PATH`, ...) is an environment variable.
	if (isDiagnosticPathKeyName(key)) return false;
	if (identifierValid && words.includes('path')) return true;
	if (hasDiagnosticKeyShape(key)) return false;
	if (isUpperKey) {
		if (!/^[A-Z][A-Z0-9_]*$/.test(key)) return false;
		if (upper === 'PROXY' || upper.startsWith('PROXY_') || upper.endsWith('_PROXY')) {
			return true;
		}
		if (
			upper.startsWith('PATH_') ||
			upper.endsWith('_PATH') ||
			/(?:PATH|_FILE|_DIR|_HOME|_SOCK)$/.test(upper)
		) {
			return true;
		}
		if (knownEnvPrefixes.some((prefix) => upper.startsWith(prefix))) return true;
		// Unknown uppercase identifiers are not automatically environment
		// variables: ordinary uppercase diagnostics (`REGION`, `PHASE`,
		// `VERSION`, `TARGET`, ...) must survive. Actual env blocks/exports and
		// multi-assignment dumps are handled by their surrounding context.
		return false;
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
	'app',
	'applications',
	'backup',
	'backups',
	'bin',
	'boot',
	'cache',
	'cert',
	'certs',
	'certificates',
	'config',
	'data',
	'deploy',
	'deployments',
	'dev',
	'etc',
	'file',
	'files',
	'home',
	'key',
	'keys',
	'lib',
	'lib64',
	'log',
	'logs',
	'media',
	'mnt',
	'opt',
	'pki',
	'private',
	'proc',
	'release',
	'releases',
	'root',
	'run',
	'sbin',
	'secret',
	'secrets',
	'srv',
	'ssh',
	'ssl',
	'storage',
	'sys',
	'temp',
	'tmp',
	'uploads',
	'usr',
	'var',
	'volumes',
	'workspace'
]);

// Explicit filesystem roots are strong path evidence even when a line also
// carries HTTP status context. Non-root segments are only filesystem evidence
// when multiple segments corroborate (`/metrics/data/file`).
const filesystemRootSegments = new Set([
	...filesystemPathSegments,
	'snap',
	'nix',
	'flatpak',
	'ostree'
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

function pathnameOnly(pathValue: string): string {
	const queryIndex = pathValue.search(/[?#]/);
	return queryIndex === -1 ? pathValue : pathValue.slice(0, queryIndex);
}

function pathSegments(pathValue: string): string[] {
	return pathnameOnly(pathValue)
		.split('/')
		.slice(1)
		.map((segment) => segment.toLowerCase())
		.filter(Boolean);
}

function pathSegmentsWithCase(pathValue: string): string[] {
	return pathnameOnly(pathValue)
		.split('/')
		.slice(1)
		.filter(Boolean);
}

function pathHasNonWebExtension(segments: string[]): boolean {
	const last = segments[segments.length - 1] ?? '';
	const extension = /\.([a-z0-9]{1,8})$/.exec(last)?.[1];
	return extension !== undefined && !webAssetExtensions.has(extension);
}

const sensitivePathWords = new Set([
	'credential',
	'credentials',
	'key',
	'keys',
	'password',
	'passwords',
	'pki',
	'private',
	'secret',
	'secrets',
	'ssh',
	'ssl'
]);

function pathHasSensitiveFilesystemWords(segments: string[]): boolean {
	return segments.some((segment) =>
		splitIdentifierWords(segment).some((word) => sensitivePathWords.has(word))
	);
}

function pathHasCapitalizedSegment(pathValue: string): boolean {
	// URL routes are conventionally lowercase; capitalized first/root segments
	// (`/Users/...`, `/Library/...`, `/System/...`) are strong filesystem
	// evidence without maintaining a root-name blocklist.
	return pathSegmentsWithCase(pathValue).some((segment) => /^[A-Z]/.test(segment));
}

function pathHasApiNamespace(pathValue: string): boolean {
	return /^\/api(?:\/|$)/i.test(pathnameOnly(pathValue));
}

function pathHasStrongFilesystemIndicators(pathValue: string): boolean {
	if (!pathValue.startsWith('/')) return false;
	const segments = pathSegments(pathValue);
	if (segments.length === 0) return false;
	if (filesystemRootSegments.has(segments[0])) return true;
	const filesystemSegmentCount = segments.filter((segment) =>
		filesystemPathSegments.has(segment)
	).length;
	if (filesystemSegmentCount >= 2) return true;
	return pathHasNonWebExtension(segments);
}

function lineHasHttpRequestContext(text: string): boolean {
	if (
		/\b(?:method|host|request_id|http_status|duration_ms|level|error_type|task_id|trace_id|msg)\s*[:=]/i.test(
			text
		)
	) {
		return true;
	}
	if (/\b(?:status|status_code|http_status)\s*[:=]\s*["']?[A-Za-z0-9_-]+/i.test(text)) {
		return true;
	}
	return /(?:^|\s)["']?[1-5]\d{2}["']?(?:\s|$)/.test(text);
}

/**
 * Classify a lowercase `path` value. Versioned API routes and route-like
 * values remain diagnostics, while filesystem roots/extensions and explicit
 * secret/file segments are env-path evidence even with HTTP-looking status.
 */
function looksLikeRequestRoutePath(value: string, contextText = ''): boolean {
	const trimmed = unwrapPathValue(value);
	if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return false;
	if (trimmed === '/') return lineHasHttpRequestContext(contextText);
	const pathname = pathnameOnly(trimmed);
	const segments = pathSegments(pathname);
	const hasQueryOrFragment = trimmed.length > pathname.length;
	// Explicit secret/credential-shaped path segments override route evidence,
	// including versioned routes (`/api/v1/secrets/file`).
	if (pathHasSensitiveFilesystemWords(segments)) return false;
	if (/^\/(?:api\/)?v\d+(?:\.\d+)?(?:\/|$)/i.test(pathname)) return true;
	if (segments.some((segment) => /^v\d+(?:\.\d+)?$/.test(segment))) return true;
	// An explicit API namespace is route evidence even when later segments
	// share names with filesystem directories (`/api/config/settings`,
	// `/api/data/export`, `/api/files/list`, ...); sensitive segments above
	// still take precedence.
	if (pathHasApiNamespace(pathname)) return true;
	if (pathHasStrongFilesystemIndicators(pathname)) return false;
	if (pathHasCapitalizedSegment(pathname)) return false;
	if (hasQueryOrFragment) return true;
	// Remaining absolute paths without explicit filesystem roots/evidence are
	// route-like (`/login`, `/oauth/token`, `/oauth/authorize/consent`,
	// `/packages/list`, `/health/live/ready`, ...).
	return true;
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
			if (quote === 'ansi-c' ? ch === "'" : ch === quote) {
				quote = null;
			}
			continue;
		}
		if (ch === '$' && line[i + 1] === "'") {
			quote = 'ansi-c';
			i += 1;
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
			if (quote === 'ansi-c' ? ch === "'" : ch === quote) {
				quote = null;
			}
			continue;
		}
		if (ch === '$' && text[i + 1] === "'") {
			quote = 'ansi-c';
			current += "$'";
			i += 1;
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

function isBashFunctionEnvAssignment(text: string): boolean {
	return /^["']?BASH_FUNC_[^=\s"'`]+%%["']?\s*=/.test(text);
}

function decodeAnsiCShellWord(value: string): string {
	let decoded = '';
	for (let i = 0; i < value.length; i += 1) {
		const ch = value[i];
		if (ch !== '\\' || i + 1 >= value.length) {
			decoded += ch;
			continue;
		}
		i += 1;
		const escaped = value[i];
		if (escaped === '\n' || escaped === '\r') continue;
		if (/[0-7]/.test(escaped)) {
			let digits = escaped;
			while (
				digits.length < 3 &&
				i + 1 < value.length &&
				/[0-7]/.test(value[i + 1])
			) {
				i += 1;
				digits += value[i];
			}
			decoded += String.fromCharCode(parseInt(digits, 8));
			continue;
		}
		if (escaped === 'x' || escaped === 'u' || escaped === 'U') {
			const maxDigits = escaped === 'x' ? 2 : escaped === 'u' ? 4 : 8;
			let digits = '';
			while (
				digits.length < maxDigits &&
				i + 1 < value.length &&
				/[0-9A-Fa-f]/.test(value[i + 1])
			) {
				i += 1;
				digits += value[i];
			}
			if (digits) {
				const codePoint = parseInt(digits, 16);
				decoded +=
					codePoint <= 0x10ffff ? String.fromCodePoint(codePoint) : escaped + digits;
				continue;
			}
		}
		switch (escaped) {
			case "'":
			case '"':
			case '\\':
				decoded += escaped;
				break;
			case 'n':
				decoded += '\n';
				break;
			case 'r':
				decoded += '\r';
				break;
			case 't':
				decoded += '\t';
				break;
			case 'b':
				decoded += '\b';
				break;
			case 'f':
				decoded += '\f';
				break;
			case 'v':
				decoded += '\v';
				break;
			case 'a':
				decoded += '\x07';
				break;
			case 'e':
			case 'E':
				decoded += '\x1b';
				break;
			default:
				decoded += escaped;
				break;
		}
	}
	return decoded;
}

function readAnsiCQuotedContent(text: string, start: number): { content: string; end: number } {
	let i = start;
	let raw = '';
	while (i < text.length) {
		const ch = text[i];
		if (ch === '\\' && i + 1 < text.length) {
			raw += ch + text[i + 1];
			i += 2;
			continue;
		}
		if (ch === "'") return { content: raw, end: i + 1 };
		raw += ch;
		i += 1;
	}
	return { content: raw, end: i };
}

function decodeShellWordPrefix(text: string): string {
	let decoded = '';
	let i = 0;
	while (i < text.length) {
		const ch = text[i];
		if (/\s/.test(ch)) break;
		if (ch === '$' && text[i + 1] === "'") {
			const ansi = readAnsiCQuotedContent(text, i + 2);
			decoded += decodeAnsiCShellWord(ansi.content);
			i = ansi.end;
			continue;
		}
		if (ch === '$' && text[i + 1] === '"') {
			i += 1;
			continue;
		}
		if (ch === "'") {
			i += 1;
			while (i < text.length) {
				const quoteChar = text[i];
				if (quoteChar === "'") {
					i += 1;
					break;
				}
				decoded += quoteChar;
				i += 1;
			}
			continue;
		}
		if (ch === '"') {
			i += 1;
			while (i < text.length) {
				const quoteChar = text[i];
				if (quoteChar === '\\' && i + 1 < text.length) {
					const next = text[i + 1];
					if (next === '\n' || next === '\r') {
						i += 2;
						continue;
					}
					if (next === '"' || next === '\\' || next === '$' || next === '`') {
						decoded += next;
						i += 2;
						continue;
					}
					decoded += quoteChar;
					i += 1;
					continue;
				}
				if (quoteChar === '"') {
					i += 1;
					break;
				}
				decoded += quoteChar;
				i += 1;
			}
			continue;
		}
		if (ch === '\\' && i + 1 < text.length) {
			if (text[i + 1] === '\n' || text[i + 1] === '\r') {
				i += 2;
				continue;
			}
			decoded += text[i + 1];
			i += 2;
			continue;
		}
		decoded += ch;
		i += 1;
	}
	return decoded;
}

function isShellEnvAssignmentStart(text: string): boolean {
	const decoded = decodeShellWordPrefix(text);
	return (
		/^[A-Za-z_][A-Za-z0-9_]*\s*=/.test(decoded) ||
		isBashFunctionEnvAssignment(decoded)
	);
}

function readShellWordAt(text: string, start: number): { text: string; end: number } | null {
	if (start >= text.length || /\s/.test(text[start])) return null;
	let i = start;
	let quote: string | null = null;
	let escaped = false;
	while (i < text.length) {
		const ch = text[i];
		if (escaped) {
			escaped = false;
			i += 1;
			continue;
		}
		if (quote) {
			if (quote === "'") {
				if (ch === "'") {
					quote = null;
				}
				i += 1;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				i += 1;
				continue;
			}
			if (quote === 'ansi-c' ? ch === "'" : ch === quote) {
				quote = null;
			}
			i += 1;
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			i += 1;
			continue;
		}
		if (ch === '$' && text[i + 1] === "'") {
			quote = 'ansi-c';
			i += 2;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			quote = ch;
			i += 1;
			continue;
		}
		if (/\s/.test(ch)) break;
		i += 1;
	}
	return { text: text.slice(start, i), end: i };
}

interface EnvLongOptionSpec {
	requiresArg: boolean;
	splitString?: boolean;
}

const envLongOptionSpecs: Record<string, EnvLongOptionSpec> = {
	'ignore-environment': { requiresArg: false },
	null: { requiresArg: false },
	debug: { requiresArg: false },
	unset: { requiresArg: true },
	chdir: { requiresArg: true },
	'split-string': { requiresArg: true, splitString: true },
	argv0: { requiresArg: true },
	'block-signal': { requiresArg: false },
	'default-signal': { requiresArg: false },
	'ignore-signal': { requiresArg: false },
	'list-signal-handling': { requiresArg: false },
	help: { requiresArg: false },
	version: { requiresArg: false }
};

const envShortOptionsWithArg = new Set(['u', 'C', 'S', 'a']);

function resolveEnvLongOption(
	optionName: string
): { requiresArg: boolean; splitString: boolean } | null {
	const name = optionName.startsWith('--') ? optionName.slice(2) : optionName;
	if (!name) return null;
	const matches = Object.keys(envLongOptionSpecs).filter((candidate) =>
		candidate.startsWith(name)
	);
	if (matches.length !== 1) return null;
	const spec = envLongOptionSpecs[matches[0]];
	return { requiresArg: spec.requiresArg, splitString: spec.splitString === true };
}

function unquoteShellWord(text: string): string {
	let value = text.trim();
	if (value.length >= 3 && value.startsWith("$'") && value.endsWith("'")) {
		return decodeAnsiCShellWord(value.slice(2, -1));
	}
	if (value.length >= 2) {
		const first = value[0];
		if ((first === '"' || first === "'") && value[value.length - 1] === first) {
			value = value.slice(1, -1);
		}
	}
	return value;
}

function splitShellWords(text: string): string[] {
	const tokens: string[] = [];
	let index = 0;
	while (index < text.length) {
		while (index < text.length && /\s/.test(text[index])) index += 1;
		if (index >= text.length) break;
		const word = readShellWordAt(text, index);
		if (!word) {
			index += 1;
			continue;
		}
		tokens.push(unquoteShellWord(word.text));
		index = word.end;
	}
	return tokens;
}

function splitStringContainsAssignment(value: string): boolean {
	const tokens = splitShellWords(unquoteShellWord(value));
	let index = 0;
	while (index < tokens.length) {
		const token = tokens[index];
		if (!token) {
			index += 1;
			continue;
		}
		if (token === '--') {
			index += 1;
			break;
		}
		if (token.startsWith('--')) {
			const equalsIndex = token.indexOf('=');
			const optionName = equalsIndex === -1 ? token : token.slice(0, equalsIndex);
			const attachedValue = equalsIndex === -1 ? null : token.slice(equalsIndex + 1);
			const spec = resolveEnvLongOption(optionName);
			if (!spec) return false;
			let optionValue = attachedValue;
			if (spec.requiresArg && optionValue === null) {
				if (index + 1 >= tokens.length) return false;
				index += 1;
				optionValue = tokens[index];
			}
			if (
				spec.splitString &&
				optionValue !== null &&
				splitStringContainsAssignment(optionValue)
			) {
				return true;
			}
			index += 1;
			continue;
		}
		if (token.startsWith('-') && token.length > 1) {
			const flags = token.slice(1);
			let consumedNext = false;
			for (let flagIndex = 0; flagIndex < flags.length; flagIndex += 1) {
				const flag = flags[flagIndex];
				if (!envShortOptionsWithArg.has(flag)) continue;
				let optionValue: string;
				if (flagIndex < flags.length - 1) {
					optionValue = flags.slice(flagIndex + 1);
				} else {
					if (index + 1 >= tokens.length) return false;
					optionValue = tokens[index + 1];
					consumedNext = true;
				}
				if (flag === 'S' && splitStringContainsAssignment(optionValue)) return true;
				break;
			}
			index += consumedNext ? 2 : 1;
			continue;
		}
		break;
	}
	if (index >= tokens.length) return false;
	return isShellEnvAssignmentStart(tokens[index]);
}

function isEnvCommandAssignmentLine(text: string): boolean {
	const cleaned = stripListMarker(stripInlineComment(text)).trim();
	const match = cleaned.match(/^env(?:[ \t]+|$)(.*)$/s);
	if (!match) return false;
	let rest = match[1].trimStart();
	let splitStringAssignment = false;
	while (rest.startsWith('-')) {
		const word = readShellWordAt(rest, 0);
		if (!word) return false;
		const option = word.text;
		rest = rest.slice(word.end).trimStart();
		if (option === '--') break;
		if (option.startsWith('--')) {
			const equalsIndex = option.indexOf('=');
			const optionName = equalsIndex === -1 ? option : option.slice(0, equalsIndex);
			const attachedValue = equalsIndex === -1 ? null : option.slice(equalsIndex + 1);
			const spec = resolveEnvLongOption(optionName);
			if (!spec) return false;
			let optionValue = attachedValue;
			if (spec.requiresArg && optionValue === null) {
				const arg = readShellWordAt(rest, 0);
				if (!arg) return false;
				optionValue = arg.text;
				rest = rest.slice(arg.end).trimStart();
			}
			if (
				spec.splitString &&
				optionValue !== null &&
				splitStringContainsAssignment(optionValue)
			) {
				splitStringAssignment = true;
			}
		} else {
			const flags = option.slice(1);
			for (let flagIndex = 0; flagIndex < flags.length; flagIndex += 1) {
				const flag = flags[flagIndex];
				if (!envShortOptionsWithArg.has(flag)) continue;
				let optionValue: string;
				if (flagIndex < flags.length - 1) {
					optionValue = flags.slice(flagIndex + 1);
				} else {
					const arg = readShellWordAt(rest, 0);
					if (!arg) return false;
					optionValue = arg.text;
					rest = rest.slice(arg.end).trimStart();
				}
				if (flag === 'S' && splitStringContainsAssignment(optionValue)) {
					splitStringAssignment = true;
				}
				break;
			}
		}
	}
	if (splitStringAssignment) return true;
	return rest.length > 0 && isShellEnvAssignmentStart(rest);
}

function parseDeclareTypesetAssignment(
	text: string
): { body: string; exported: boolean } | null {
	const cleaned = stripListMarker(stripInlineComment(text)).trim();
	const match = cleaned.match(/^(?:declare|typeset)(?:[ \t]+(.*))?$/s);
	if (!match || match[1] === undefined) return null;
	let rest = match[1].trimStart();
	let exported = false;
	while (rest.startsWith('-')) {
		const word = readShellWordAt(rest, 0);
		if (!word) break;
		const option = word.text;
		rest = rest.slice(word.end).trimStart();
		if (option === '--') break;
		if (option === '--export') {
			exported = true;
		} else if (/^-[^-]/.test(option) && option.slice(1).includes('x')) {
			exported = true;
		}
	}
	if (!rest || !isShellEnvAssignmentStart(rest)) return null;
	return { body: rest, exported };
}

function isDeclareTypesetEnvAssignment(text: string): boolean {
	const parsed = parseDeclareTypesetAssignment(text);
	if (!parsed) return false;
	return parsed.exported || isEnvAssignmentSequence(parsed.body);
}

function isExportEnvAssignment(text: string): boolean {
	const cleaned = stripListMarker(stripInlineComment(text)).trim();
	const match = cleaned.match(/^export(?:[ \t]+(.*))?$/s);
	if (!match || match[1] === undefined) return false;
	let rest = match[1].trimStart();
	while (rest.startsWith('-')) {
		const word = readShellWordAt(rest, 0);
		if (!word) break;
		rest = rest.slice(word.end).trimStart();
		if (word.text === '--') break;
	}
	return rest.length > 0 && isShellEnvAssignmentStart(rest);
}

function joinShellLineContinuations(lines: string[], startIndex: number): string {
	let combined = lines[startIndex];
	let index = startIndex;
	while (combined.endsWith('\\') && index + 1 < lines.length) {
		combined = combined.slice(0, -1) + lines[index + 1].trimStart();
		index += 1;
	}
	return combined;
}

interface ShellHeredoc {
	delimiter: string;
	stripTabs: boolean;
}

type ShellCaseState = 'await-in' | 'pattern' | 'body';

interface ShellNormalFrame {
	kind: 'normal';
	root: boolean;
	parenDepth: number;
	braceDepth: number;
	caseStates: ShellCaseState[];
	conditionalDepth: number;
	atCommandStart: boolean;
	timePrefix: boolean;
	coprocPrefix: boolean;
	functionPrefix: boolean;
}

interface ShellArithmeticFrame {
	kind: 'arithmetic';
	closer: ')' | ']';
	depth: number;
}

interface ShellArrayFrame {
	kind: 'array';
	depth: number;
}

interface ShellParameterFrame {
	kind: 'parameter';
}

interface ShellExtglobFrame {
	kind: 'extglob';
	depth: number;
}

interface ShellQuoteFrame {
	kind: 'single' | 'ansi-c' | 'double' | 'backtick';
}

type ShellScanFrame =
	| ShellNormalFrame
	| ShellArithmeticFrame
	| ShellArrayFrame
	| ShellParameterFrame
	| ShellExtglobFrame
	| ShellQuoteFrame;

interface ShellEnvScanState {
	frames: ShellScanFrame[];
	heredocs: ShellHeredoc[];
}

function createRootShellFrame(): ShellNormalFrame {
	return {
		kind: 'normal',
		root: true,
		parenDepth: 0,
		braceDepth: 0,
		caseStates: [],
		conditionalDepth: 0,
		atCommandStart: true,
		timePrefix: false,
		coprocPrefix: false,
		functionPrefix: false
	};
}

function createCommandShellFrame(): ShellNormalFrame {
	return {
		kind: 'normal',
		root: false,
		parenDepth: 0,
		braceDepth: 0,
		caseStates: [],
		conditionalDepth: 0,
		atCommandStart: true,
		timePrefix: false,
		coprocPrefix: false,
		functionPrefix: false
	};
}

function cloneShellEnvScanState(state: ShellEnvScanState): ShellEnvScanState {
	return {
		frames: state.frames.map((frame) =>
			frame.kind === 'normal'
				? { ...frame, caseStates: [...frame.caseStates] }
				: { ...frame }
		) as ShellScanFrame[],
		heredocs: state.heredocs.map((heredoc) => ({ ...heredoc }))
	};
}

function activeShellFrame(state: ShellEnvScanState): ShellScanFrame {
	return state.frames[state.frames.length - 1];
}

function hasOpenShellStructure(state: ShellEnvScanState, trackBraces: boolean): boolean {
	const root = state.frames[0];
	const rootBracesOpen =
		trackBraces && root?.kind === 'normal' && root.braceDepth > 0;
	return state.frames.length > 1 || rootBracesOpen;
}

function isShellEnvScanClosed(state: ShellEnvScanState, trackBraces: boolean): boolean {
	return (
		state.frames.length === 1 &&
		!hasOpenShellStructure(state, trackBraces) &&
		state.heredocs.length === 0
	);
}

function resetShellLineStart(state: ShellEnvScanState, previousBackslash: boolean): void {
	if (previousBackslash) return;
	const frame = activeShellFrame(state);
	if (frame?.kind === 'normal') {
		frame.atCommandStart = frame.conditionalDepth === 0;
		frame.timePrefix = false;
		frame.coprocPrefix = false;
		frame.functionPrefix = false;
	}
}

function isShellIdentifierStart(ch: string | undefined): boolean {
	return ch !== undefined && /[A-Za-z_]/.test(ch);
}

function isShellIdentifierChar(ch: string | undefined): boolean {
	return ch !== undefined && /[A-Za-z0-9_]/.test(ch);
}

function readHeredocDelimiter(
	line: string,
	start: number
): { delimiter: string; stripTabs: boolean; end: number } | null {
	let pos = start;
	let stripTabs = false;
	if (line[pos] === '-') {
		stripTabs = true;
		pos += 1;
	}
	while (pos < line.length && (line[pos] === ' ' || line[pos] === '\t')) pos += 1;
	if (pos >= line.length) return null;
	let delimiter = '';
	let quote: string | null = null;
	let escaped = false;
	while (pos < line.length) {
		const ch = line[pos];
		if (escaped) {
			delimiter += ch;
			escaped = false;
			pos += 1;
			continue;
		}
		if (quote) {
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				pos += 1;
				continue;
			}
			if (quote === 'ansi-c' ? ch === "'" : ch === quote) {
				quote = null;
				pos += 1;
				continue;
			}
			delimiter += ch;
			pos += 1;
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			pos += 1;
			continue;
		}
		if (ch === '$' && line[pos + 1] === "'") {
			quote = 'ansi-c';
			pos += 2;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			quote = ch;
			pos += 1;
			continue;
		}
		if (/\s/.test(ch) || /[;|&()<>]/.test(ch)) break;
		delimiter += ch;
		pos += 1;
	}
	if (!delimiter) return null;
	return { delimiter, stripTabs, end: pos };
}

function isStandaloneShellBrace(line: string, index: number): boolean {
	const previous = index === 0 ? undefined : line[index - 1];
	const next = index + 1 >= line.length ? undefined : line[index + 1];
	const isBoundary = (ch: string | undefined): boolean =>
		ch === undefined || /[\s;|&()<>]/.test(ch);
	return isBoundary(previous) && isBoundary(next);
}

function isShellDoubleBracketStart(line: string, index: number): boolean {
	if (line[index] !== '[' || line[index + 1] !== '[') return false;
	const previous = index === 0 ? undefined : line[index - 1];
	const next = line[index + 2];
	const isBoundary = (ch: string | undefined): boolean =>
		ch === undefined || /[\s;|&()<>]/.test(ch);
	return isBoundary(previous) && isBoundary(next);
}

function isShellDoubleBracketEnd(line: string, index: number): boolean {
	if (line[index] !== ']' || line[index + 1] !== ']') return false;
	const previous = index === 0 ? undefined : line[index - 1];
	const next = line[index + 2];
	const isBoundary = (ch: string | undefined): boolean =>
		ch === undefined || /[\s;|&()<>]/.test(ch);
	return isBoundary(previous) && isBoundary(next);
}

function isShellExtglobStart(line: string, index: number): boolean {
	const ch = line[index];
	if (ch !== '@' && ch !== '!' && ch !== '+' && ch !== '?' && ch !== '*') return false;
	return line[index + 1] === '(';
}

function isShellProcessSubstitutionStart(line: string, index: number): boolean {
	return (line[index] === '<' || line[index] === '>') && line[index + 1] === '(';
}

type ShellSubscriptParseFrame =
	| { kind: 'subscript'; depth: number }
	| { kind: 'command'; parenDepth: number }
	| { kind: 'arithmetic-paren'; depth: number }
	| { kind: 'legacy-arithmetic'; depth: number }
	| { kind: 'parameter' }
	| { kind: 'extglob'; depth: number }
	| { kind: 'quote'; quote: "'" | '"' | 'ansi-c' | '`' };

function hasClosedShellArraySubscript(text: string, openIndex: number): boolean {
	const frames: ShellSubscriptParseFrame[] = [{ kind: 'subscript', depth: 1 }];
	let escaped = false;
	for (let i = openIndex + 1; i < text.length; i += 1) {
		const ch = text[i];
		const top = frames[frames.length - 1];
		if (top.kind === 'quote') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\' && top.quote !== "'") {
				escaped = true;
				continue;
			}
			if (top.quote === '"') {
				if (ch === '$' && text[i + 1] === '(') {
					if (text[i + 2] === '(') {
						frames.push({ kind: 'arithmetic-paren', depth: 2 });
						i += 2;
					} else {
						frames.push({ kind: 'command', parenDepth: 0 });
						i += 1;
					}
					continue;
				}
				if (ch === '$' && text[i + 1] === '{') {
					frames.push({ kind: 'parameter' });
					i += 1;
					continue;
				}
				if (ch === '$' && text[i + 1] === '[') {
					frames.push({ kind: 'legacy-arithmetic', depth: 1 });
					i += 1;
					continue;
				}
				if (ch === '`') {
					frames.push({ kind: 'quote', quote: '`' });
					continue;
				}
			}
			if (
				(top.quote === 'ansi-c' && ch === "'") ||
				(top.quote === '"' && ch === '"') ||
				(top.quote === "'" && ch === "'") ||
				(top.quote === '`' && ch === '`')
			) {
				frames.pop();
			}
			continue;
		}
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			continue;
		}
		if (ch === '$' && text[i + 1] === "'") {
			frames.push({ kind: 'quote', quote: 'ansi-c' });
			i += 1;
			continue;
		}
		if (ch === '$' && text[i + 1] === '"') {
			frames.push({ kind: 'quote', quote: '"' });
			i += 1;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			frames.push({ kind: 'quote', quote: ch });
			continue;
		}
		if (ch === '$' && text[i + 1] === '{') {
			frames.push({ kind: 'parameter' });
			i += 1;
			continue;
		}
		if (ch === '$' && text[i + 1] === '(') {
			if (text[i + 2] === '(') {
				frames.push({ kind: 'arithmetic-paren', depth: 2 });
				i += 2;
			} else {
				frames.push({ kind: 'command', parenDepth: 0 });
				i += 1;
			}
			continue;
		}
		if (ch === '$' && text[i + 1] === '[') {
			frames.push({ kind: 'legacy-arithmetic', depth: 1 });
			i += 1;
			continue;
		}
		if (isShellProcessSubstitutionStart(text, i)) {
			frames.push({ kind: 'command', parenDepth: 0 });
			i += 1;
			continue;
		}
		if (isShellExtglobStart(text, i)) {
			frames.push({ kind: 'extglob', depth: 1 });
			i += 1;
			continue;
		}
		if (top.kind === 'subscript') {
			if (ch === '[') {
				top.depth += 1;
			} else if (ch === ']') {
				top.depth -= 1;
				if (top.depth <= 0) return true;
			}
			continue;
		}
		if (top.kind === 'command') {
			if (ch === '#' && (i === 0 || /[\s;|&(]/.test(text[i - 1]))) {
				const newline = text.indexOf('\n', i);
				if (newline === -1) return false;
				i = newline;
				continue;
			}
			if (ch === '(') {
				top.parenDepth += 1;
			} else if (ch === ')') {
				if (top.parenDepth > 0) top.parenDepth -= 1;
				else frames.pop();
			}
			continue;
		}
		if (top.kind === 'arithmetic-paren') {
			if (ch === '(') {
				top.depth += 1;
			} else if (ch === ')') {
				top.depth -= 1;
				if (top.depth <= 0) frames.pop();
			}
			continue;
		}
		if (top.kind === 'legacy-arithmetic') {
			if (ch === '[') {
				top.depth += 1;
			} else if (ch === ']') {
				top.depth -= 1;
				if (top.depth <= 0) frames.pop();
			}
			continue;
		}
		if (top.kind === 'parameter') {
			if (ch === '}') frames.pop();
			continue;
		}
		if (top.kind === 'extglob') {
			if (ch === '(') {
				top.depth += 1;
			} else if (ch === ')') {
				top.depth -= 1;
				if (top.depth <= 0) frames.pop();
			}
			continue;
		}
	}
	return false;
}
function isShellArraySubscriptStart(
	line: string,
	index: number,
	futureLines?: string[]
): boolean {
	if (line[index] !== '[') return false;
	const previous = index === 0 ? undefined : line[index - 1];
	if (previous === undefined) return false;
	if (!isShellIdentifierChar(previous) && previous !== ']') return false;
	if (futureLines && futureLines.length > 0) {
		const text = [line.slice(index), ...futureLines].join('\n');
		return hasClosedShellArraySubscript(text, 0);
	}
	return hasClosedShellArraySubscript(line, index);
}

function isShellArrayLiteralStart(line: string, index: number): boolean {
	if (line[index] !== '(') return false;
	let pos = index - 1;
	if (line[pos] !== '=') return false;
	pos -= 1;
	if (line[pos] === '+') pos -= 1;
	const nameEnd = pos + 1;
	while (pos >= 0 && isShellIdentifierChar(line[pos])) pos -= 1;
	const name = line.slice(pos + 1, nameEnd);
	if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(name)) return false;
	return pos < 0 || /[\s;|&(){}]/.test(line[pos]);
}

function readShellFunctionNameEnd(line: string, start: number): number {
	let i = start;
	let quote: "'" | '"' | 'ansi-c' | '`' | null = null;
	let escaped = false;
	while (i < line.length) {
		const ch = line[i];
		if (escaped) {
			escaped = false;
			i += 1;
			continue;
		}
		if (quote) {
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				i += 1;
				continue;
			}
			if (quote === 'ansi-c' ? ch === "'" : ch === quote) quote = null;
			i += 1;
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			i += 1;
			continue;
		}
		if (ch === '$' && line[i + 1] === "'") {
			quote = 'ansi-c';
			i += 2;
			continue;
		}
		if (ch === '$' && line[i + 1] === '"') {
			quote = '"';
			i += 2;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			quote = ch;
			i += 1;
			continue;
		}
		if (/\s/.test(ch) || /[;|&()<>{}]/.test(ch)) break;
		i += 1;
	}
	return i;
}

function scanShellEnvContinuationLine(
	line: string,
	state: ShellEnvScanState,
	stopWhenClosed: boolean,
	trackBraces: boolean,
	context?: { lines: string[]; lineIndex: number }
): { stopPosition: number | null; backslashContinuation: boolean } {
	let escaped = false;
	for (let i = 0; i < line.length; i += 1) {
		const ch = line[i];
		const top = activeShellFrame(state);
		if (top.kind === 'single') {
			if (ch === "'") {
				state.frames.pop();
				if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
					return { stopPosition: i + 1, backslashContinuation: false };
				}
			}
			continue;
		}
		if (top.kind === 'ansi-c') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === "'") {
				state.frames.pop();
				if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
					return { stopPosition: i + 1, backslashContinuation: false };
				}
			}
			continue;
		}
		if (top.kind === 'double') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '"') {
				state.frames.pop();
				if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
					return { stopPosition: i + 1, backslashContinuation: false };
				}
				continue;
			}
			if (ch === '`') {
				state.frames.push({ kind: 'backtick' });
				continue;
			}
			if (ch === '$' && line[i + 1] === '{') {
				state.frames.push({ kind: 'parameter' });
				i += 1;
				continue;
			}
			if (ch === '$' && line[i + 1] === '[') {
				state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
				i += 1;
				continue;
			}
			if (ch === '$' && line[i + 1] === '(') {
				if (line[i + 2] === '(') {
					state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
					i += 2;
				} else {
					state.frames.push(createCommandShellFrame());
					i += 1;
				}
			}
			continue;
		}
		if (top.kind === 'backtick') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '`') {
				state.frames.pop();
				if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
					return { stopPosition: i + 1, backslashContinuation: false };
				}
			}
			continue;
		}
		if (top.kind === 'extglob') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '$' && line[i + 1] === "'") {
				state.frames.push({ kind: 'ansi-c' });
				i += 1;
				continue;
			}
			if (ch === '$' && (line[i + 1] === '"' || line[i + 1] === '`')) {
				state.frames.push({ kind: line[i + 1] === '"' ? 'double' : 'backtick' });
				i += 1;
				continue;
			}
			if (ch === '"' || ch === "'" || ch === '`') {
				state.frames.push({
					kind: ch === '"' ? 'double' : ch === "'" ? 'single' : 'backtick'
				});
				continue;
			}
			if (ch === '$' && line[i + 1] === '{') {
				state.frames.push({ kind: 'parameter' });
				i += 1;
				continue;
			}
			if (ch === '$' && line[i + 1] === '(') {
				if (line[i + 2] === '(') {
					state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
					i += 2;
				} else {
					state.frames.push(createCommandShellFrame());
					i += 1;
				}
				continue;
			}
			if (ch === '$' && line[i + 1] === '[') {
				state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
				i += 1;
				continue;
			}
			if (isShellProcessSubstitutionStart(line, i)) {
				state.frames.push(createCommandShellFrame());
				i += 1;
				continue;
			}
			if (ch === '(') {
				top.depth += 1;
			} else if (ch === ')') {
				top.depth -= 1;
				if (top.depth <= 0) {
					state.frames.pop();
					if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
						return { stopPosition: i + 1, backslashContinuation: false };
					}
				}
			}
			continue;
		}
		if (top.kind === 'array') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '#' && (i === 0 || /[\s;|&(]/.test(line[i - 1]))) {
				break;
			}
			if (ch === '$' && line[i + 1] === "'") {
				state.frames.push({ kind: 'ansi-c' });
				i += 1;
				continue;
			}
			if (ch === '$' && (line[i + 1] === '"' || line[i + 1] === '`')) {
				state.frames.push({ kind: line[i + 1] === '"' ? 'double' : 'backtick' });
				i += 1;
				continue;
			}
			if (ch === '"' || ch === "'" || ch === '`') {
				state.frames.push({
					kind: ch === '"' ? 'double' : ch === "'" ? 'single' : 'backtick'
				});
				continue;
			}
			if (ch === '$' && line[i + 1] === '{') {
				state.frames.push({ kind: 'parameter' });
				i += 1;
				continue;
			}
			if (ch === '$' && line[i + 1] === '(') {
				if (line[i + 2] === '(') {
					state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
					i += 2;
				} else {
					state.frames.push(createCommandShellFrame());
					i += 1;
				}
				continue;
			}
			if (ch === '$' && line[i + 1] === '[') {
				state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
				i += 1;
				continue;
			}
			if (isShellProcessSubstitutionStart(line, i)) {
				state.frames.push(createCommandShellFrame());
				i += 1;
				continue;
			}
			if (isShellExtglobStart(line, i)) {
				state.frames.push({ kind: 'extglob', depth: 1 });
				i += 1;
				continue;
			}
			if (ch === '(') {
				top.depth += 1;
			} else if (ch === ')') {
				top.depth -= 1;
				if (top.depth <= 0) {
					state.frames.pop();
					if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
						return { stopPosition: i + 1, backslashContinuation: false };
					}
				}
			}
			continue;
		}
		if (top.kind === 'parameter') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '$' && line[i + 1] === "'") {
				state.frames.push({ kind: 'ansi-c' });
				i += 1;
				continue;
			}
			if (ch === '$' && (line[i + 1] === '"' || line[i + 1] === '`')) {
				state.frames.push({ kind: line[i + 1] === '"' ? 'double' : 'backtick' });
				i += 1;
				continue;
			}
			if (ch === '"' || ch === "'" || ch === '`') {
				state.frames.push({
					kind: ch === '"' ? 'double' : ch === "'" ? 'single' : 'backtick'
				});
				continue;
			}
			if (ch === '$' && line[i + 1] === '{') {
				state.frames.push({ kind: 'parameter' });
				i += 1;
				continue;
			}
			if (ch === '$' && line[i + 1] === '(') {
				if (line[i + 2] === '(') {
					state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
					i += 2;
				} else {
					state.frames.push(createCommandShellFrame());
					i += 1;
				}
				continue;
			}
			if (ch === '$' && line[i + 1] === '[') {
				state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
				i += 1;
				continue;
			}
			if (
				ch === '[' &&
				isShellArraySubscriptStart(
					line,
					i,
					context ? context.lines.slice(context.lineIndex + 1) : undefined
				)
			) {
				state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
				continue;
			}
			if (isShellProcessSubstitutionStart(line, i)) {
				state.frames.push(createCommandShellFrame());
				i += 1;
				continue;
			}
			if (isShellExtglobStart(line, i)) {
				state.frames.push({ kind: 'extglob', depth: 1 });
				i += 1;
				continue;
			}
			if (ch === '}') {
				state.frames.pop();
				if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
					return { stopPosition: i + 1, backslashContinuation: false };
				}
			}
			continue;
		}
		if (top.kind === 'arithmetic') {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '$' && line[i + 1] === "'") {
				state.frames.push({ kind: 'ansi-c' });
				i += 1;
				continue;
			}
			if (ch === '$' && (line[i + 1] === '"' || line[i + 1] === '`')) {
				state.frames.push({ kind: line[i + 1] === '"' ? 'double' : 'backtick' });
				i += 1;
				continue;
			}
			if (ch === '"' || ch === "'" || ch === '`') {
				state.frames.push({
					kind: ch === '"' ? 'double' : ch === "'" ? 'single' : 'backtick'
				});
				continue;
			}
			if (ch === '$' && line[i + 1] === '{') {
				state.frames.push({ kind: 'parameter' });
				i += 1;
				continue;
			}
			if (ch === '$' && line[i + 1] === '(') {
				if (line[i + 2] === '(') {
					state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
					i += 2;
				} else {
					state.frames.push(createCommandShellFrame());
					i += 1;
				}
				continue;
			}
			if (ch === '$' && line[i + 1] === '[') {
				state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
				i += 1;
				continue;
			}
			const opens = top.closer === ')' ? '(' : '[';
			if (ch === opens) {
				top.depth += 1;
			} else if (ch === top.closer) {
				top.depth -= 1;
				if (top.depth <= 0) {
					state.frames.pop();
					if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
						return { stopPosition: i + 1, backslashContinuation: false };
					}
				}
			}
			continue;
		}

		if (top.kind !== 'normal') continue;
		const normal = top;
		if (escaped) {
			escaped = false;
			normal.atCommandStart = false;
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			continue;
		}
		if (ch === '#' && (i === 0 || /[\s;|&()]/.test(line[i - 1]))) {
			break;
		}
		if (isShellProcessSubstitutionStart(line, i)) {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push(createCommandShellFrame());
			i += 1;
			continue;
		}
		if (isShellExtglobStart(line, i)) {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({ kind: 'extglob', depth: 1 });
			i += 1;
			continue;
		}
		if (normal.conditionalDepth > 0 && isShellDoubleBracketEnd(line, i)) {
			normal.conditionalDepth -= 1;
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			i += 1;
			continue;
		}
		if (
			normal.conditionalDepth === 0 &&
			normal.atCommandStart &&
			normal.caseStates[normal.caseStates.length - 1] !== 'pattern' &&
			isShellDoubleBracketStart(line, i)
		) {
			normal.conditionalDepth += 1;
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			i += 1;
			continue;
		}
		if (
			normal.conditionalDepth > 0 &&
			(ch === '{' ||
				ch === '}' ||
				ch === '(' ||
				ch === ')' ||
				ch === '!' ||
				ch === ';' ||
				ch === '&' ||
				ch === '|' ||
				ch === '<' ||
				ch === '>')
		) {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			continue;
		}
		if (normal.functionPrefix && normal.atCommandStart) {
			if (ch === ' ' || ch === '\t') continue;
			if (!/[;|&()<>{}]/.test(ch)) {
				const nameEnd = readShellFunctionNameEnd(line, i);
				if (nameEnd > i) {
					normal.functionPrefix = false;
					normal.atCommandStart = true;
					normal.timePrefix = false;
					normal.coprocPrefix = false;
					i = nameEnd - 1;
					continue;
				}
			}
		}
		if (normal.timePrefix && normal.atCommandStart && ch === '-' && line[i + 1] !== '>') {
			const option = readShellWordAt(line, i);
			if (option) {
				normal.atCommandStart = true;
				if (option.text === '--') normal.timePrefix = false;
				i = option.end - 1;
				continue;
			}
		}
		if (ch === '$' && line[i + 1] === "'") {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({ kind: 'ansi-c' });
			i += 1;
			continue;
		}
		if (ch === '$' && line[i + 1] === '{') {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({ kind: 'parameter' });
			i += 1;
			continue;
		}
		if (ch === '$' && line[i + 1] === '[') {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
			i += 1;
			continue;
		}
		if (ch === '$' && line[i + 1] === '(') {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			if (line[i + 2] === '(') {
				state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
				i += 2;
			} else {
				state.frames.push(createCommandShellFrame());
				i += 1;
			}
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({
				kind: ch === '"' ? 'double' : ch === "'" ? 'single' : 'backtick'
			});
			continue;
		}
		if (
			ch === '[' &&
			!normal.atCommandStart &&
			normal.conditionalDepth === 0 &&
			isShellArraySubscriptStart(
				line,
				i,
				context ? context.lines.slice(context.lineIndex + 1) : undefined
			)
		) {
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({ kind: 'arithmetic', closer: ']', depth: 1 });
			continue;
		}
		if (line.startsWith('<<<', i)) {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			i += 2;
			continue;
		}
		if (ch === '<' && line[i + 1] === '<' && line[i + 2] !== '<') {
			const heredoc = readHeredocDelimiter(line, i + 2);
			if (heredoc) {
				state.heredocs.push({
					delimiter: heredoc.delimiter,
					stripTabs: heredoc.stripTabs
				});
				i = heredoc.end - 1;
				normal.atCommandStart = false;
				continue;
			}
		}
		if (ch === ';' || ch === '&' || ch === '|') {
			if (normal.caseStates[normal.caseStates.length - 1] === 'pattern') {
				normal.atCommandStart = false;
				normal.timePrefix = false;
				normal.coprocPrefix = false;
				normal.functionPrefix = false;
				continue;
			}
			if (normal.caseStates[normal.caseStates.length - 1] === 'body') {
				let terminatorLength = 0;
				if (line.startsWith(';;&', i)) terminatorLength = 3;
				else if (line.startsWith(';;', i)) terminatorLength = 2;
				else if (line.startsWith(';&', i)) terminatorLength = 2;
				if (terminatorLength > 0) {
					normal.caseStates[normal.caseStates.length - 1] = 'pattern';
					normal.atCommandStart = true;
					normal.timePrefix = false;
					normal.coprocPrefix = false;
					normal.functionPrefix = false;
					i += terminatorLength - 1;
					continue;
				}
			}
			normal.atCommandStart = true;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			continue;
		}
		if (ch === ' ' || ch === '\t') {
			continue;
		}
		if (ch === '(' && normal.caseStates[normal.caseStates.length - 1] === 'pattern') {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			continue;
		}
		if (ch === '(' && isShellArrayLiteralStart(line, i)) {
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			state.frames.push({ kind: 'array', depth: 1 });
			continue;
		}
		if (ch === '(' && line[i + 1] === '(' && normal.atCommandStart) {
			state.frames.push({ kind: 'arithmetic', closer: ')', depth: 2 });
			normal.atCommandStart = false;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			i += 1;
			continue;
		}
		if ((ch === '{' || ch === '}') && normal.caseStates[normal.caseStates.length - 1] === 'pattern') {
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			normal.atCommandStart = false;
			continue;
		}
		if (
			(ch === '{' || ch === '}') &&
			(trackBraces || !normal.root) &&
			isStandaloneShellBrace(line, i)
		) {
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			if (ch === '{') {
				if (normal.atCommandStart) {
					normal.braceDepth += 1;
					normal.atCommandStart = true;
					continue;
				}
				normal.atCommandStart = false;
				continue;
			}
			if (normal.atCommandStart) {
				if (normal.braceDepth > 0) normal.braceDepth -= 1;
				normal.atCommandStart = false;
				if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
					return { stopPosition: i + 1, backslashContinuation: false };
				}
				continue;
			}
			normal.atCommandStart = false;
			continue;
		}
		if (ch === '!' && normal.atCommandStart) {
			continue;
		}
		if (isShellIdentifierStart(ch) && (i === 0 || !isShellIdentifierChar(line[i - 1]))) {
			let wordEnd = i + 1;
			while (wordEnd < line.length && isShellIdentifierChar(line[wordEnd])) wordEnd += 1;
			const word = line.slice(i, wordEnd);
			const nextCh = line[wordEnd];
			const hasWordBoundary = nextCh === undefined || /[\s;|&()<>]/.test(nextCh);
			const caseTop = normal.caseStates[normal.caseStates.length - 1];
			if (caseTop === 'await-in' && word === 'in' && hasWordBoundary) {
				normal.caseStates[normal.caseStates.length - 1] = 'pattern';
				normal.atCommandStart = true;
				normal.timePrefix = false;
				normal.coprocPrefix = false;
				normal.functionPrefix = false;
				i = wordEnd - 1;
				continue;
			}
			if (
				caseTop === 'pattern' &&
				!(word === 'esac' && normal.atCommandStart && hasWordBoundary)
			) {
				normal.timePrefix = false;
				normal.coprocPrefix = false;
				normal.functionPrefix = false;
				normal.atCommandStart = false;
				i = wordEnd - 1;
				continue;
			}
			if (normal.functionPrefix && hasWordBoundary) {
				normal.functionPrefix = false;
				normal.atCommandStart = true;
				i = wordEnd - 1;
				continue;
			}
			if (normal.coprocPrefix && hasWordBoundary) {
				let lookahead = wordEnd;
				while (lookahead < line.length && /[ \t]/.test(line[lookahead])) lookahead += 1;
				const nextAfterName = line[lookahead];
				if (
					nextAfterName === '{' ||
					nextAfterName === '(' ||
					nextAfterName === undefined ||
					nextAfterName === '\\'
				) {
					normal.coprocPrefix = false;
					normal.atCommandStart = true;
					i = wordEnd - 1;
					continue;
				}
				normal.coprocPrefix = false;
			}
			const isReservedStart = normal.atCommandStart && hasWordBoundary;
			normal.timePrefix = false;
			if (isReservedStart && word === 'case') {
				normal.caseStates.push('await-in');
				normal.atCommandStart = false;
			} else if (isReservedStart && word === 'esac' && normal.caseStates.length > 0) {
				normal.caseStates.pop();
				normal.atCommandStart = false;
			} else if (isReservedStart && word === 'time') {
				normal.timePrefix = true;
				normal.atCommandStart = true;
			} else if (isReservedStart && word === 'coproc') {
				normal.coprocPrefix = true;
				normal.atCommandStart = true;
			} else if (isReservedStart && word === 'function') {
				normal.functionPrefix = true;
				normal.atCommandStart = true;
			} else if (
				isReservedStart &&
				/^(?:if|then|elif|else|while|until|do|for|select)$/.test(word)
			) {
				normal.atCommandStart = true;
			} else {
				normal.atCommandStart = false;
			}
			i = wordEnd - 1;
			continue;
		}
		if (ch === '(') {
			if (!normal.root) normal.parenDepth += 1;
			normal.atCommandStart = true;
			normal.timePrefix = false;
			normal.coprocPrefix = false;
			normal.functionPrefix = false;
			continue;
		}
		if (ch === ')') {
			if (normal.caseStates[normal.caseStates.length - 1] === 'pattern') {
				normal.caseStates[normal.caseStates.length - 1] = 'body';
				normal.atCommandStart = true;
				normal.timePrefix = false;
				normal.coprocPrefix = false;
				normal.functionPrefix = false;
				continue;
			}
			if (normal.root) {
				normal.atCommandStart = true;
				normal.timePrefix = false;
				normal.coprocPrefix = false;
				normal.functionPrefix = false;
				continue;
			}
			if (normal.parenDepth > 0) {
				normal.parenDepth -= 1;
				normal.atCommandStart = true;
				normal.timePrefix = false;
				normal.coprocPrefix = false;
				normal.functionPrefix = false;
				continue;
			}
			if (normal.caseStates.length > 0) {
				normal.atCommandStart = true;
				continue;
			}
			if (normal.braceDepth > 0) {
				normal.atCommandStart = true;
				continue;
			}
			state.frames.pop();
			if (stopWhenClosed && isShellEnvScanClosed(state, trackBraces)) {
				return { stopPosition: i + 1, backslashContinuation: false };
			}
			continue;
		}
		normal.atCommandStart = false;
	}
	return { stopPosition: null, backslashContinuation: escaped };
}

function shellEnvContinuationSuffix(suffix: string): string {
	const trimmed = suffix.trimStart();
	if (!trimmed) return '';
	const candidate = trimmed.replace(/^[;,][ \t]*/, '');
	if (!candidate || candidate.startsWith('#') || !restStartsDiagnosticSibling(candidate)) return '';
	return ` ${candidate}`;
}

function looksLikeFollowingDiagnosticLine(line: string): boolean {
	const trimmed = line.trim();
	if (!trimmed) return false;
	if (startsWithKnownDiagnosticAssignment(trimmed)) return true;
	const lower = trimmed.toLowerCase();
	if (
		/^["']?(?:echo|printf|cat|curl|wget|grep|sed|awk|return|local|export|readonly|declare|typeset|env|if|then|else|elif|fi|for|while|do|done|case|esac|function|source|\.)\b/.test(
			lower
		)
	) {
		return false;
	}
	if (/\b(?:status|status_code|http_status|code|retry|duration_ms|error_type|level)\s*[:=]/i.test(trimmed)) {
		return true;
	}
	return /\b(?:failed|failure|error|errored|timeout|timed out|refused|denied|forbidden|unauthorized|invalid|missing|unavailable|crashed|panic|exception|warning|aborted|cancelled|canceled|conflict|could not|cannot|unable|not found)\b/.test(
		lower
	);
}

function looksLikeShellDumpClosureLine(line: string): boolean {
	const trimmed = line.trim();
	if (!trimmed) return false;
	if (/^[)}\]]+(?:[ \t;,&|)]|$)/.test(trimmed)) return true;
	if (/^(?:;;&?|;&)(?:[ \t;]|$)/.test(trimmed)) return true;
	return /^(?:esac|fi|done)(?:\b|[;)}\]]|$)/.test(trimmed);
}

function hasAmbiguousUnresolvedShellStructure(
	state: ShellEnvScanState,
	trackBraces: boolean
): boolean {
	if (state.heredocs.length > 0) return true;
	const root = state.frames[0];
	if (!root || root.kind !== 'normal') return true;
	if (state.frames.length === 1) {
		return root.caseStates.length > 0 || root.conditionalDepth > 0;
	}
	if (
		state.frames.length === 2 &&
		root.braceDepth === 0 &&
		!trackBraces &&
		root.caseStates.length === 0 &&
		root.conditionalDepth === 0
	) {
		const child = state.frames[1];
		return !(
			child.kind === 'single' ||
			child.kind === 'ansi-c' ||
			child.kind === 'double' ||
			child.kind === 'backtick'
		);
	}
	return true;
}

function hasSuspiciousUnresolvedTail(lines: string[], startIndex: number): boolean {
	for (let index = startIndex; index < lines.length; index += 1) {
		const line = lines[index];
		if (!line.trim()) continue;
		if (!looksLikeFollowingDiagnosticLine(line)) return true;
		if (looksLikeShellDumpClosureLine(line)) return true;
	}
	return false;
}

function shellEnvStructureResolves(
	lines: string[],
	startIndex: number,
	initialState: ShellEnvScanState,
	trackBraces: boolean,
	initialBackslash: boolean
): boolean {
	const state = cloneShellEnvScanState(initialState);
	let previousBackslash = initialBackslash;
	const isOpen = (): boolean =>
		hasOpenShellStructure(state, trackBraces) || state.heredocs.length > 0;
	for (let lineIndex = startIndex + 1; lineIndex < lines.length; lineIndex += 1) {
		const line = lines[lineIndex];
		if (state.heredocs.length > 0) {
			const heredoc = state.heredocs[0];
			const candidate = heredoc.stripTabs ? line.replace(/^\t+/, '') : line;
			if (candidate === heredoc.delimiter) state.heredocs.shift();
			previousBackslash = false;
			continue;
		}
		if (!isOpen() && !previousBackslash) return true;
		resetShellLineStart(state, previousBackslash);
		const scan = scanShellEnvContinuationLine(line, state, true, trackBraces, {
			lines,
			lineIndex
		});
		previousBackslash = scan.backslashContinuation;
		if (scan.stopPosition !== null) return true;
		if (!isOpen() && !scan.backslashContinuation) return true;
	}
	return !isOpen() && !previousBackslash;
}

function collectShellEnvContinuation(
	lines: string[],
	startIndex: number
): { endIndex: number; suffix: string; failClosed: boolean } {
	const state: ShellEnvScanState = {
		frames: [createRootShellFrame()],
		heredocs: []
	};
	const firstLine = lines[startIndex];
	const trackBraces =
		/BASH_FUNC_[^=\s"'`]+%%/.test(firstLine) || /=\s*\(\)\s*\{/.test(firstLine);
	const firstScan = scanShellEnvContinuationLine(firstLine, state, false, trackBraces, {
		lines,
		lineIndex: startIndex
	});
	if (
		!hasOpenShellStructure(state, trackBraces) &&
		state.heredocs.length === 0 &&
		!firstScan.backslashContinuation
	) {
		return { endIndex: startIndex, suffix: '', failClosed: false };
	}
	// If the structure never closes before EOF, treat it as an unterminated env
	// dump and stop at the next diagnostic-looking line instead of swallowing
	// the rest of the log.
	const structureResolves = shellEnvStructureResolves(
		lines,
		startIndex,
		state,
		trackBraces,
		firstScan.backslashContinuation
	);
	let lastIndex = startIndex;
	let suffix = '';
	let failClosed = false;
	let previousBackslash = firstScan.backslashContinuation;
	for (let lineIndex = startIndex + 1; lineIndex < lines.length; lineIndex += 1) {
		const line = lines[lineIndex];
		const isOpen = hasOpenShellStructure(state, trackBraces) || state.heredocs.length > 0;
		if (
			!structureResolves &&
			isOpen &&
			(looksLikeFollowingDiagnosticLine(line) || looksLikeShellDumpClosureLine(line))
		) {
			if (
				hasAmbiguousUnresolvedShellStructure(state, trackBraces) ||
				hasSuspiciousUnresolvedTail(lines, lineIndex)
			) {
				failClosed = true;
			}
			break;
		}
		if (state.heredocs.length > 0) {
			const heredoc = state.heredocs[0];
			const candidate = heredoc.stripTabs ? line.replace(/^\t+/, '') : line;
			if (candidate === heredoc.delimiter) state.heredocs.shift();
			lastIndex = lineIndex;
			previousBackslash = false;
			continue;
		}
		resetShellLineStart(state, previousBackslash);
		const wasOpen = hasOpenShellStructure(state, trackBraces);
		const scan = scanShellEnvContinuationLine(line, state, wasOpen, trackBraces, {
			lines,
			lineIndex
		});
		lastIndex = lineIndex;
		previousBackslash = scan.backslashContinuation;
		if (scan.stopPosition !== null) {
			suffix = shellEnvContinuationSuffix(line.slice(scan.stopPosition));
			break;
		}
		if (
			!hasOpenShellStructure(state, trackBraces) &&
			state.heredocs.length === 0 &&
			!scan.backslashContinuation
		) {
			break;
		}
	}
	if (
		!failClosed &&
		(lastIndex + 1 < lines.length) &&
		lines.slice(lastIndex + 1).some((line) => looksLikeShellDumpClosureLine(line))
	) {
		failClosed = true;
	}
	if (
		!failClosed &&
		!structureResolves &&
		hasAmbiguousUnresolvedShellStructure(state, trackBraces)
	) {
		failClosed = true;
	}
	return { endIndex: lastIndex, suffix, failClosed };
}

function parseShellAssignmentToken(token: string): { key: string; value: string } | null {
	const decoded = decodeShellWordPrefix(token);
	const match = decoded.match(/^([A-Za-z_][A-Za-z0-9_]*)=(.*)$/s);
	if (!match) return null;
	return { key: match[1], value: match[2] };
}

function isEnvAssignmentSequence(text: string): boolean {
	const cleaned = stripListMarker(stripInlineComment(text)).trim();
	if (!cleaned) return false;
	// Bash exports shell functions using `BASH_FUNC_<name>%%=() { ... }`.
	// This key shape is outside the regular identifier grammar and the value
	// is arbitrary shell syntax, so recognize it before token splitting.
	if (
		/^(?:(?:export\s+)|(?:(?:environment_variables|environment|env_vars|env)\s*(?:[:=]\s*|\s+)))?["']?BASH_FUNC_[^=\s"'`]+%%["']?\s*=/.test(
			cleaned
		)
	) {
		return true;
	}
	const tokens = splitAssignmentTokens(cleaned);
	if (tokens.length === 0) return false;
	let hasStrongEnvKey = false;
	let hasAmbiguousLowerEnv = false;
	let hasDiagnosticKey = false;
	for (let tokenIndex = 0; tokenIndex < tokens.length; tokenIndex += 1) {
		const token = tokens[tokenIndex];
		const parsed = parseShellAssignmentToken(token);
		if (!parsed) {
			// A strong env assignment may have an unquoted shell value with
			// whitespace/pipes/escapes (`PS1=\u@\h \w`, `LESSOPEN=|lesspipe %s`).
			// Once that leading key is established, trailing non-assignment
			// pieces belong to its value. Lowercase ambiguous keys (`user=...`)
			// and diagnostic keys remain ordinary diagnostics.
			return tokenIndex > 0 && hasStrongEnvKey;
		}
		const { key, value } = parsed;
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
	['auth', 'keys'],
	['x', 'key'],
	['x', 'keys']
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
	quotedKey: boolean;
}

interface CliFlagMatch {
	valueStart: number;
	spaced: boolean;
}

interface ValueRedactionContext {
	spaced: boolean;
	allowSiblingFlag?: boolean;
	allowSiblingAssignment?: boolean;
	consumeCliSeparators?: boolean;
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

function readBracketIndexEnd(text: string, start: number): number {
	if (text[start] !== '[') return -1;
	let i = start + 1;
	let quote: string | null = null;
	let escaped = false;
	while (i < text.length) {
		const ch = text[i];
		if (ch === '\n' || ch === '\r') return -1;
		if (quote) {
			if (escaped) {
				escaped = false;
				i += 1;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				i += 1;
				continue;
			}
			if (ch === quote) {
				if (quote === "'" && text[i + 1] === "'") {
					i += 2;
					continue;
				}
				quote = null;
			}
			i += 1;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			quote = ch;
			i += 1;
			continue;
		}
		if (ch === ']') return i + 1;
		i += 1;
	}
	return -1;
}

function matchKeyAssignmentAt(text: string, index: number): KeyAssignmentMatch | null {
	const first = text[index];
	let key: string;
	let pos: number;
	const quotedKey = first === '"' || first === "'";
	if (quotedKey) {
		if (index > 0 && isDiagnosticKeyChar(text[index - 1])) return null;
		const quoted = readQuotedStringAt(text, index);
		if (!quoted || quoted.content.length === 0 || quoted.content.length > 128) return null;
		key = quoted.content;
		pos = quoted.end;
		while (text[pos] === '[') {
			const bracketEnd = readBracketIndexEnd(text, pos);
			if (bracketEnd === -1) break;
			pos = bracketEnd;
		}
	} else {
		if (first === '-' || !isDiagnosticKeyChar(first)) return null;
		if (index > 0 && isDiagnosticKeyChar(text[index - 1])) return null;
		const maskedStart = index;
		let j = index + 1;
		while (j < text.length) {
			if (isDiagnosticKeyChar(text[j])) {
				j += 1;
				continue;
			}
			if (text[j] === '[') {
				const bracketEnd = readBracketIndexEnd(text, j);
				if (bracketEnd !== -1) {
					j = bracketEnd;
					continue;
				}
			}
			break;
		}
		key = text.slice(maskedStart, j);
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
		spaced: valueStart > afterSeparator,
		quotedKey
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
	while (pos < text.length && /[A-Za-z0-9_.-]/.test(text[pos])) pos += 1;
	while (text[pos] === '[') {
		const bracketEnd = readBracketIndexEnd(text, pos);
		if (bracketEnd === -1) break;
		pos = bracketEnd;
	}
	const flagName = text.slice(nameStart, pos);
	if (!isSensitiveCliFlag(flagName)) return null;
	let spaced = false;
	if (text[pos] === '=' || text[pos] === ':') {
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

function restStartsDiagnosticSibling(rest: string): boolean {
	if (rest.startsWith('#')) return true;
	if (looksLikeCliFlagAt(rest, 0)) return true;
	const keyToken = readKeyTokenAt(rest, 0);
	if (!keyToken) return false;
	if (!readAssignmentSeparatorAfter(rest, keyToken.end)) return false;
	return isDiagnosticFieldKey(keyToken.key) || isSensitiveDiagnosticKey(keyToken.key);
}

function isPlausibleClosingQuoteAfter(
	text: string,
	closeIndex: number,
	lineEnd: number
): boolean {
	const skipSpace = (start: number): number => {
		let pos = start;
		while (pos < lineEnd && (text[pos] === ' ' || text[pos] === '\t' || text[pos] === '\r')) {
			pos += 1;
		}
		return pos;
	};
	let pos = closeIndex + 1;
	if (pos >= lineEnd) return true;
	const ch = text[pos];
	if (ch === ' ' || ch === '\t' || ch === '\r') {
		pos = skipSpace(pos);
		if (pos >= lineEnd) return true;
		const rest = text.slice(pos, lineEnd);
		if (restStartsDiagnosticSibling(rest)) return true;
		// A sibling assignment after the closing delimiter is strong evidence
		// that the quote terminated the credential token.
		const keyToken = readKeyTokenAt(rest, 0);
		if (keyToken && readAssignmentSeparatorAfter(rest, keyToken.end)) return true;
		return false;
	}
	if ('&,;)}].:!?'.includes(ch)) {
		// Interior quoted terms often end with punctuation (`"part", more...`).
		// Only treat trailing punctuation as a real delimiter when it is
		// followed by a clear diagnostic/flag boundary or the end of the line.
		while (pos < lineEnd && '&,;)}].:!?'.includes(text[pos])) pos += 1;
		pos = skipSpace(pos);
		if (pos >= lineEnd) return true;
		return restStartsDiagnosticSibling(text.slice(pos, lineEnd));
	}
	return false;
}

function isInlineQuotedProseTerm(
	text: string,
	lineStart: number,
	positions: number[]
): boolean {
	if (positions.length !== 2) return false;
	const [openIndex, closeIndex] = positions;
	if (openIndex === lineStart) return false;
	if (!/\s/.test(text[openIndex - 1])) return false;
	if (closeIndex <= openIndex + 1) return false;
	return !/\s/.test(text[openIndex + 1]);
}

/**
 * Find a plausible closing quote for a credential value. A same-line close is
 * always accepted. Cross-line continuation accepts the first quote that
 * plausibly ends the token, while skipping balanced prose quoted terms
 * (`failed to parse "vm" ...`) so following diagnostic lines are preserved.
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
		let nextLineStart = -1;
		if (lineEnd === -1) {
			lineEnd = text.length;
		} else {
			nextLineStart = lineEnd + 1;
		}
		const line = text.slice(lineStart, lineEnd);
		if (line.trim().length > 0 && startsWithKnownDiagnosticAssignment(line)) {
			return -1;
		}
		const positions = findQuotePositionsOnLine(text, lineStart, lineEnd, quote);
		if (positions.length > 0) {
			// Pair interior quoted terms (`"one" "two"`, `"two"` at line
			// start) and keep only unmatched quotes as immediate closing
			// candidates. A closing quote of a pair can still terminate the
			// credential when no non-diagnostic continuation follows, but not
			// while the next line keeps the credential open.
			const pairedCloses = new Set<number>();
			for (let p = 0; p < positions.length; ) {
				const open = positions[p];
				const close = positions[p + 1];
				const prevChar = open === lineStart ? ' ' : text[open - 1];
				const opensTerm =
					open === lineStart || /[\s=:,(\[]/.test(prevChar);
				const termContent = close === undefined ? '' : text.slice(open + 1, close);
				if (close !== undefined && opensTerm && termContent.length > 0) {
					pairedCloses.add(close);
					p += 2;
				} else {
					p += 1;
				}
			}
			let nextNonBlankLine = '';
			let lookahead = nextLineStart;
			while (lookahead !== -1) {
				let lookaheadEnd = text.indexOf('\n', lookahead);
				if (lookaheadEnd === -1) lookaheadEnd = text.length;
				const candidateLine = text.slice(lookahead, lookaheadEnd);
				if (candidateLine.trim().length > 0) {
					nextNonBlankLine = candidateLine;
					break;
				}
				if (lookaheadEnd >= text.length) break;
				lookahead = lookaheadEnd + 1;
			}
			const nextLineContinues =
				nextNonBlankLine.length > 0 &&
				!startsWithKnownDiagnosticAssignment(nextNonBlankLine);
			// Multi-word credentials (`correct horse battery staple"`,
			// `it is user's secret'`, `secret with "quote" pair`) are valid
			// continuations. A balanced inline quoted term after prose
			// (`failed to parse "vm" status=ok`) is not a closing delimiter.
			const inlineProseTerm = isInlineQuotedProseTerm(text, lineStart, positions);
			// Ignore quotes that belong to a diagnostic sibling's own quoted
			// value (`secret" status="ok"`).
			let siblingStart = lineEnd;
			for (let scan = lineStart + 1; scan < lineEnd; scan += 1) {
				const prev = text[scan - 1];
				if (prev !== ' ' && prev !== '\t' && prev !== '\r') continue;
				if (restStartsDiagnosticSibling(text.slice(scan, lineEnd))) {
					siblingStart = scan;
					break;
				}
			}
			for (let p = 0; p < positions.length; p += 1) {
				const closeIndex = positions[p];
				if (closeIndex >= siblingStart) break;
				if (inlineProseTerm && p === 1) continue;
				if (pairedCloses.has(closeIndex) && nextLineContinues) continue;
				if (!isPlausibleClosingQuoteAfter(text, closeIndex, lineEnd)) continue;
				return closeIndex;
			}
			// Interior quote pairs may precede the real closing quote on a
			// later continuation line; keep scanning rather than rejecting the
			// whole continuation.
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

function findValueTokenEnd(
	text: string,
	start: number,
	consumeCliSeparators = false
): number {
	let i = start;
	const closers: string[] = [];
	while (i < text.length) {
		const ch = text[i];
		if (ch === ',' || ch === ';') {
			if (consumeCliSeparators) {
				const next = text[i + 1];
				const nextIsWhitespace = next === undefined || /\s/.test(next);
				const nextIsSibling =
					!nextIsWhitespace &&
					(looksLikeCliFlagAt(text, i + 1) ||
						looksLikeSiblingAssignmentAt(text, i + 1) ||
						isSensitiveSiblingAssignmentAt(text, i + 1));
				if (!nextIsWhitespace && !nextIsSibling) {
					i += 1;
					continue;
				}
			}
			break;
		}
		if (/\s/.test(ch) || ch === '&') break;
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
			const end = findValueTokenEnd(text, closeIndex + 1, context.consumeCliSeparators);
			return { end, replacement: `${first}[redacted]${first}` };
		}
		const lineBreak = text.slice(valueStart).search(/[\r\n]/);
		const end = lineBreak === -1 ? text.length : valueStart + lineBreak;
		return { end, replacement: `${first}[redacted]` };
	}

	if (first === '{' || first === '[') {
		const closeIndex = findMatchingStructuredClose(text, valueStart);
		if (closeIndex !== -1) {
			const end = findValueTokenEnd(text, closeIndex + 1, context.consumeCliSeparators);
			return { end, replacement: '[redacted]' };
		}
	}

	if (first === '(') {
		const closeIndex = findMatchingWrapperClose(text, valueStart, '(', ')');
		if (closeIndex !== -1) {
			const end = findValueTokenEnd(text, closeIndex + 1, context.consumeCliSeparators);
			return { end, replacement: '([redacted])' };
		}
	}

	const end = findValueTokenEnd(text, valueStart, context.consumeCliSeparators);
	if (end === valueStart) return null;
	const token = text.slice(valueStart, end);
	// Preserve leading opening delimiters such as `(` in unmatched wrappers.
	const leading = token.match(/^[([{]+/)?.[0] ?? '';
	return { end, replacement: `${leading}[redacted]` };
}

function isCredentialHeaderKey(key: string): boolean {
	// Whole-value header semantics apply to every credential-shaped key,
	// including plain/plural forms (`Credential`, `Password`,
	// `X-Credentials`, `Api-Keys`, `X-Keys`, `credentials`, `passwords`,
	// `api_keys`, ...), not just compound hyphenated header names.
	return isSensitiveDiagnosticKey(key);
}

function isHeaderStyleCredentialKey(key: string): boolean {
	const words = splitIdentifierWords(key);
	if (
		words.includes('authorization') ||
		words.includes('authorizations') ||
		words.includes('cookie') ||
		words.includes('cookies')
	) {
		return true;
	}
	if (/^x[-_]/i.test(key) || key.includes('-')) return true;
	return false;
}

function isQuotedAssignmentSiblingAt(text: string, index: number): boolean {
	if (text[index] !== '"' && text[index] !== "'") return false;
	const keyToken = readKeyTokenAt(text, index);
	if (!keyToken) return false;
	return readAssignmentSeparatorAfter(text, keyToken.end) !== null;
}

function splitHeaderParamSegments(text: string): string[] {
	let segmentStart = 0;
	let quote: string | null = null;
	let escaped = false;
	const segments: string[] = [];
	for (let i = 0; i <= text.length; i += 1) {
		const ch = text[i];
		if (i < text.length && quote) {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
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
		if (i < text.length && (ch === '"' || ch === "'" || ch === '`')) {
			quote = ch;
			continue;
		}
		if (i === text.length || ch === ',') {
			segments.push(text.slice(segmentStart, i));
			segmentStart = i + 1;
		}
	}
	return segments;
}

function isHeaderParamSegment(segment: string): boolean {
	return /^[A-Za-z][A-Za-z0-9_.-]*\s*=/.test(segment.trim());
}

function isParameterizedAuthorizationLine(line: string): boolean {
	const trimmed = line.trimStart();
	if (/^Digest(?:\s|$)/i.test(trimmed)) return true;
	const scheme = /^[A-Za-z][A-Za-z0-9_-]*(?:\s+|$)/.exec(trimmed);
	const rest = scheme ? trimmed.slice(scheme[0].length) : trimmed;
	const firstSegment = splitHeaderParamSegments(rest).find((segment) => segment.trim().length > 0);
	// Parameterized schemes start with a `key=value` parameter (Digest or a
	// scheme-less parameter list). A raw credential token followed by a
	// diagnostic-looking assignment can still be a sibling (`Token abc,
	// status=ok`), so it must not force whole-line parameterized scanning.
	return firstSegment !== undefined && isHeaderParamSegment(firstSegment);
}

/**
 * When an Authorization/credential header contains a diagnostic-looking
 * `key=value` segment, inspect the rest of the line: if another non-diagnostic
 * header parameter follows (`status=401, response="secret"`, `method=GET,
 * response=...`), the looked-alike is part of the header value rather than a
 * following diagnostic sibling.
 */
function hasLaterHeaderParameter(text: string, tokenStart: number, lineEnd: number): boolean {
	const keyToken = readKeyTokenAt(text, tokenStart);
	if (!keyToken) return false;
	const separator = readAssignmentSeparatorAfter(text, keyToken.end);
	if (!separator) return false;
	let pos = separator.separatorIndex + 1;
	while (pos < lineEnd && (text[pos] === ' ' || text[pos] === '\t')) pos += 1;
	if (pos < lineEnd) {
		pos = Math.min(findValueTokenEnd(text, pos), lineEnd);
	}
	while (pos < lineEnd) {
		const ch = text[pos];
		if (ch === ' ' || ch === '\t' || ch === ',' || ch === ';' || ch === '&') {
			pos += 1;
			continue;
		}
		const nextKey = readKeyTokenAt(text, pos);
		if (!nextKey) {
			pos += 1;
			continue;
		}
		const nextSeparator = readAssignmentSeparatorAfter(text, nextKey.end);
		if (!nextSeparator) {
			pos += 1;
			continue;
		}
		if (!isDiagnosticFieldKey(nextKey.key)) return true;
		let valueStart = nextSeparator.separatorIndex + 1;
		while (valueStart < lineEnd && (text[valueStart] === ' ' || text[valueStart] === '\t')) {
			valueStart += 1;
		}
		pos =
			valueStart < lineEnd ? Math.min(findValueTokenEnd(text, valueStart), lineEnd) : valueStart;
	}
	return false;
}

function headerSiblingBoundary(text: string, valueStart: number, tokenStart: number): number {
	let boundary = tokenStart;
	while (
		boundary > valueStart &&
		(text[boundary - 1] === ' ' || text[boundary - 1] === '\t')
	) {
		boundary -= 1;
	}
	if (boundary > valueStart && ',;&'.includes(text[boundary - 1])) boundary -= 1;
	return boundary;
}

function collectIndentedContinuationEnd(text: string, start: number): number {
	let pos = start;
	let lastEnd = -1;
	while (pos < text.length) {
		let lineEnd = text.indexOf('\n', pos);
		if (lineEnd === -1) lineEnd = text.length;
		const line = text.slice(pos, lineEnd);
		if (line.trim() === '' || !/^[ \t]/.test(line)) break;
		lastEnd = lineEnd;
		if (lineEnd >= text.length) break;
		pos = lineEnd + 1;
	}
	return lastEnd;
}

function isSensitiveSiblingAssignmentAt(text: string, index: number): boolean {
	const keyToken = readKeyTokenAt(text, index);
	if (!keyToken) return false;
	if (!readAssignmentSeparatorAfter(text, keyToken.end)) return false;
	return isSensitiveDiagnosticKey(keyToken.key);
}

function isGenericSeparatorSiblingAt(text: string, index: number): boolean {
	if (index <= 0 || text[index - 1] !== '&') return false;
	const keyToken = readKeyTokenAt(text, index);
	if (!keyToken) return false;
	return readAssignmentSeparatorAfter(text, keyToken.end) !== null;
}

function redactCredentialHeaderValue(
	text: string,
	valueStart: number,
	key: string
): SensitiveValueRedaction | null {
	if (valueStart >= text.length) return null;
	const lineBreak = text.indexOf('\n', valueStart);
	const lineEnd = lineBreak === -1 ? text.length : lineBreak;
	const lineValue = text.slice(valueStart, lineEnd);
	if (lineValue.trim() === '') {
		if (lineBreak === -1) return null;
		const continuationEnd = collectIndentedContinuationEnd(text, lineBreak + 1);
		if (continuationEnd === -1) return null;
		return { end: continuationEnd, replacement: '\n[redacted]' };
	}
	const words = splitIdentifierWords(key);
	const isAuthorization = words.includes('authorization') || words.includes('authorizations');
	const headerStyle = isHeaderStyleCredentialKey(key);
	const parameterized = isAuthorization && isParameterizedAuthorizationLine(lineValue);
	let end = valueStart;
	let stoppedEarly = false;
	let initialQuoteClose = -1;
	let initialQuote = '';
	const closers: string[] = [];
	while (end < text.length) {
		const ch = text[end];
		if (ch === '\n' || ch === '\r') break;
		const atTokenStart =
			end > valueStart &&
			(text[end - 1] === ' ' ||
				text[end - 1] === '\t' ||
				',;&'.includes(text[end - 1]));
		if (!parameterized && atTokenStart) {
			const cliFlag = looksLikeCliFlagAt(text, end);
			const diagnosticSibling = looksLikeSiblingAssignmentAt(text, end);
			const quotedSibling = isQuotedAssignmentSiblingAt(text, end);
			let peerSibling = false;
			if (isSensitiveSiblingAssignmentAt(text, end)) {
				// Adjacent sensitive assignments separated only by whitespace
				// remain independent siblings; separators like `;`/`,` keep
				// header-style multi-part values intact.
				let back = end;
				while (
					back > valueStart &&
					(text[back - 1] === ' ' || text[back - 1] === '\t')
				) {
					back -= 1;
				}
				if (
					back < end &&
					back > valueStart &&
					!',;&'.includes(text[back - 1])
				) {
					peerSibling = true;
				}
			}
			const genericSeparatorSibling = isGenericSeparatorSiblingAt(text, end);
			if (
				cliFlag ||
				quotedSibling ||
				peerSibling ||
				genericSeparatorSibling ||
				(diagnosticSibling &&
					(!headerStyle || !hasLaterHeaderParameter(text, end, lineEnd)))
			) {
				end = headerSiblingBoundary(text, valueStart, end);
				stoppedEarly = true;
				break;
			}
		}
		if (ch === '(' || ch === '[' || ch === '{') {
			closers.push(ch === '(' ? ')' : ch === '[' ? ']' : '}');
			end += 1;
			continue;
		}
		if (ch === ')' || ch === ']' || ch === '}') {
			if (closers.length > 0 && closers[closers.length - 1] === ch) {
				closers.pop();
				end += 1;
				continue;
			}
			const next = text[end + 1];
			let stopAtCloser = false;
			if (
				next === undefined ||
				next === '\n' ||
				next === '\r' ||
				'&,;)}]'.includes(next)
			) {
				stopAtCloser = true;
			} else if (/\s/.test(next)) {
				let pos = end + 1;
				while (pos < lineEnd && /\s/.test(text[pos])) pos += 1;
				if (pos >= lineEnd || restStartsDiagnosticSibling(text.slice(pos, lineEnd))) {
					stopAtCloser = true;
				}
			} else if (
				looksLikeCliFlagAt(text, end + 1) ||
				looksLikeSiblingAssignmentAt(text, end + 1)
			) {
				stopAtCloser = true;
			}
			if (stopAtCloser) {
				let headerContinuation = false;
				if (headerStyle && next !== undefined && /\s/.test(next)) {
					let pos = end + 1;
					while (pos < lineEnd && /\s/.test(text[pos])) pos += 1;
					headerContinuation =
						pos < lineEnd && !restStartsDiagnosticSibling(text.slice(pos, lineEnd));
				}
				if (headerContinuation) {
					// Header values may include punctuation seams
					// (`Authorization: "Token") response=...`) before a sibling.
					end += 1;
					continue;
				}
				break;
			}
			end += 1;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			const atValueStart = end === valueStart;
			if (!atValueStart) {
				const next = text[end + 1];
				// A final quote directly before a structural delimiter/end closes
				// an enclosing string/object (`message="token: abc"`), so it is
				// preserved rather than consumed into the credential value.
				if (
					next === undefined ||
					next === '\n' ||
					next === '\r' ||
					'&,;)}].:!?'.includes(next)
				) {
					break;
				}
			}
			const closeIndex = findSafeClosingQuoteIndex(text, end, ch);
			if (closeIndex === -1) {
				if (atValueStart) return null;
				// Unmatched embedded quote/backtick stays inside the credential
				// token and is consumed up to the next sibling boundary.
				end += 1;
				continue;
			}
			if (atValueStart) {
				initialQuoteClose = closeIndex;
				initialQuote = ch;
			}
			end = closeIndex + 1;
			continue;
		}
		end += 1;
	}
	if (end === valueStart) return null;
	if (!stoppedEarly && lineBreak !== -1) {
		const continuationEnd = collectIndentedContinuationEnd(text, lineBreak + 1);
		if (continuationEnd !== -1) end = continuationEnd;
	}
	let replacement = '[redacted]';
	const first = text[valueStart];
	if (initialQuoteClose !== -1) {
		const suffix = text.slice(initialQuoteClose + 1, end);
		if (suffix.length === 0 || !/\s/.test(suffix)) {
			replacement = `${initialQuote}[redacted]${initialQuote}`;
		}
	} else if (first === '(') {
		const closeIndex = findMatchingWrapperClose(text, valueStart, '(', ')');
		if (closeIndex !== -1 && closeIndex < end) {
			const suffix = text.slice(closeIndex + 1, end);
			if (!/\s/.test(suffix)) replacement = '([redacted])';
		}
	}
	return { end, replacement };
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
				allowSiblingAssignment: cli.spaced,
				consumeCliSeparators: true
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
			const firstValueChar = text[assignment.valueStart];
			const headerAbsentStart =
				(firstValueChar === '#' && assignment.spaced) ||
				(assignment.spaced && looksLikeCliFlagAt(text, assignment.valueStart)) ||
				(assignment.separator === '=' &&
					assignment.spaced &&
					looksLikeSiblingAssignmentAt(text, assignment.valueStart));
			if (
				isCredentialHeaderKey(assignment.key) &&
				!headerAbsentStart &&
				firstValueChar !== undefined &&
				firstValueChar !== '{' &&
				firstValueChar !== '['
			) {
				const headerRedaction = redactCredentialHeaderValue(
					text,
					assignment.valueStart,
					assignment.key
				);
				if (headerRedaction) {
					result += text.slice(lastEmit, assignment.valueStart) + headerRedaction.replacement;
					lastEmit = headerRedaction.end;
					i = headerRedaction.end;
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
	let envScalarIndent: number | null = null;
	let secretBlockIndent: number | null = null;

	for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
		const line = lines[lineIndex];
		const indent = line.match(/^(\s*)/)?.[1].length ?? 0;

		if (secretBlockIndent !== null) {
			if (line.trim() === '') continue;
			if (indent > secretBlockIndent) continue;
			secretBlockIndent = null;
		}

		if (envScalarIndent !== null) {
			if (line.trim() === '') {
				sanitizedLines.push(line);
				continue;
			}
			if (indent > envScalarIndent) continue;
			envScalarIndent = null;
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
			if (
				key &&
				['environment_variables', 'environment', 'env_vars', 'env'].includes(key.toLowerCase())
			) {
				envScalarIndent = blockHeader[2].length;
				sanitizedLines.push(`${line.slice(0, indent)}[redacted environment]`);
				continue;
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
		const shellDetectionLine = joinShellLineContinuations(lines, lineIndex);
		const isShellEnvDumpLine =
			envPrefixedAssignment.test(shellDetectionLine) ||
			exportAssignment.test(shellDetectionLine) ||
			isExportEnvAssignment(shellDetectionLine) ||
			isDeclareTypesetEnvAssignment(shellDetectionLine) ||
			isEnvCommandAssignmentLine(shellDetectionLine) ||
			isEnvAssignmentSequence(shellDetectionLine);
		const isEnvDumpLine =
			isShellEnvDumpLine || isColonEnvAssignment(line, lines[lineIndex + 1] ?? '');
		if (isEnvDumpLine) {
			if (isShellEnvDumpLine) {
				const block = collectShellEnvContinuation(lines, lineIndex);
				if (block.failClosed) return '[redacted environment entry]';
				sanitizedLines.push(`[redacted environment entry]${block.suffix}`);
				lineIndex = block.endIndex;
			} else {
				sanitizedLines.push('[redacted environment entry]');
			}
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
