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

const envPrefixedAssignmentPattern =
	/^\s*(?:[-*]\s+)?(?:export\s+)?(?:environment_variables|environment|env_vars|env)\s*(?:[:=]\s*|\s+)(?:[-*]\s+)?[A-Za-z_][A-Za-z0-9_]*\s*[:=]/i;
const exportAssignmentPattern = /^\s*export\s+[A-Za-z_][A-Za-z0-9_]*\s*[:=]/;
const shellEnvironmentBuiltinWords = new Set([
	'set',
	'export',
	'declare',
	'typeset',
	'readonly'
]);

type ShellEnvironmentBuiltinKind = 'none' | 'assignment' | 'prose' | 'dump';

function classifyShellEnvironmentBuiltinLine(
	line: string
): ShellEnvironmentBuiltinKind {
	const cleaned = stripListMarker(stripInlineComment(line)).trim();
	if (!cleaned) return 'none';
	const words = readDecodedShellWords(cleaned);
	if (words.length === 0) return 'none';
	const firstLower = words[0].decoded.toLowerCase();
	if (!shellEnvironmentBuiltinWords.has(firstLower)) return 'none';
	if (words[0].unclosedQuote) return 'dump';
	let index = 1;
	while (index < words.length) {
		const value = words[index].decoded;
		if (value === '--') {
			index += 1;
			break;
		}
		if (value.startsWith('-') && value.length > 1) {
			index += 1;
			continue;
		}
		break;
	}
	for (; index < words.length; index += 1) {
		const value = words[index].decoded;
		if (
			/^[A-Za-z_][A-Za-z0-9_]*=/.test(value) ||
			isBashFunctionEnvAssignment(value)
		) {
			return 'assignment';
		}
	}
	if (words.length > 1 && isSafeDiagnosticProseInvocation(words, false)) {
		return 'prose';
	}
	// Bare and option-only environment builtins dump the shell environment
	// or declare names without values; fail closed rather than preserving.
	return 'dump';
}

function isShellEnvAssignmentLine(line: string): boolean {
	return (
		envPrefixedAssignmentPattern.test(line) ||
		exportAssignmentPattern.test(line) ||
		isExportEnvAssignment(line) ||
		isDeclareTypesetEnvAssignment(line) ||
		classifyShellEnvironmentBuiltinLine(line) === 'assignment' ||
		isEnvCommandAssignmentLine(line) ||
		isEnvAssignmentSequence(line)
	);
}

type ShellQuoteState = "'" | '"' | '`' | 'ansi-c' | null;

function shellQuoteStateAfter(
	line: string,
	initial: ShellQuoteState = null
): ShellQuoteState {
	let quote = initial;
	let escaped = false;
	for (let i = 0; i < line.length; i += 1) {
		const ch = line[i];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (quote === "'") {
			if (ch === "'") quote = null;
			continue;
		}
		if (quote === 'ansi-c') {
			if (ch === '\\') {
				escaped = true;
			} else if (ch === "'") {
				quote = null;
			}
			continue;
		}
		if (quote === '"' || quote === '`') {
			if (ch === '\\') {
				escaped = true;
			} else if (ch === quote) {
				quote = null;
			}
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			continue;
		}
		if (ch === '$' && line[i + 1] === "'") {
			quote = 'ansi-c';
			i += 1;
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			quote = ch;
		}
	}
	return quote;
}

function hasUnclosedShellQuote(line: string): boolean {
	return shellQuoteStateAfter(line, null) !== null;
}

function stripShellEscapes(line: string): string {
	let result = '';
	for (let i = 0; i < line.length; i += 1) {
		if (line[i] === '\\' && i + 1 < line.length) {
			i += 1;
			continue;
		}
		result += line[i];
	}
	return result;
}

interface ShellAssignmentPrefix {
	key: string;
	hasSubscript: boolean;
	valueStart: number;
}

function findMatchingShellSubscriptEnd(line: string, openIndex: number): number {
	const stack: string[] = [];
	let quote: ShellQuoteState = null;
	let escaped = false;
	for (let i = openIndex; i < line.length; i += 1) {
		const ch = line[i];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (quote === "'") {
			if (ch === "'") quote = null;
			continue;
		}
		if (quote === 'ansi-c') {
			if (ch === '\\') {
				escaped = true;
			} else if (ch === "'") {
				quote = null;
			}
			continue;
		}
		if (quote === '"' || quote === '`') {
			if (ch === '\\') {
				escaped = true;
			} else if (ch === quote) {
				quote = null;
			}
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			continue;
		}
		if (ch === '$' && line[i + 1] === "'") {
			quote = 'ansi-c';
			i += 1;
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			quote = ch;
			continue;
		}
		if (ch === '[' || ch === '(' || ch === '{') {
			stack.push(ch);
			continue;
		}
		if (ch === ']' || ch === ')' || ch === '}') {
			const open = ch === ']' ? '[' : ch === ')' ? '(' : '{';
			if (stack[stack.length - 1] !== open) continue;
			stack.pop();
			if (stack.length === 0) return i;
		}
	}
	return -1;
}

function readShellAssignmentPrefixAt(
	line: string,
	startIndex: number
): ShellAssignmentPrefix | null {
	const length = line.length;
	let index = startIndex;
	while (index < length && (line[index] === ' ' || line[index] === '\t')) index += 1;
	const keyStart = index;
	if (index >= length || !/[A-Za-z_]/.test(line[index])) return null;
	index += 1;
	while (index < length && /[A-Za-z0-9_]/.test(line[index])) index += 1;
	const key = line.slice(keyStart, index);
	let hasSubscript = false;
	while (index < length && (line[index] === ' ' || line[index] === '\t')) index += 1;
	if (line[index] === '[') {
		const end = findMatchingShellSubscriptEnd(line, index);
		if (end === -1) return null;
		hasSubscript = true;
		index = end + 1;
	}
	while (index < length && (line[index] === ' ' || line[index] === '\t')) index += 1;
	if (line[index] === '+') index += 1;
	if (line[index] !== '=') return null;
	return { key, hasSubscript, valueStart: index + 1 };
}

interface DangerousAssignmentValueOptions {
	allowLeadingPipe?: boolean;
	allowAnsiSemicolon?: boolean;
	allowDiagnosticCurrency?: boolean;
}

interface ShellOperatorOccurrence {
	op: string;
	start: number;
	end: number;
}

interface ShellSyntaxScan {
	forbiddenSyntax: boolean;
	operators: ShellOperatorOccurrence[];
}

/**
 * Scan shell metacharacters outside quotes. Redirections and command
 * substitutions are immediately executable syntax; control operators are
 * returned so the caller can validate the following command segment.
 */
function scanShellSyntax(text: string): ShellSyntaxScan {
	const operators: ShellOperatorOccurrence[] = [];
	let quote: "'" | '"' | null = null;
	let ansiC = false;
	for (let i = 0; i < text.length; i += 1) {
		const ch = text[i];
		if (quote === "'") {
			if (ansiC) {
				if (ch === '\\') {
					i += 1;
					continue;
				}
				if (ch === "'") {
					quote = null;
					ansiC = false;
				}
				continue;
			}
			if (ch === "'") {
				if (text[i + 1] === "'") {
					i += 1;
					continue;
				}
				quote = null;
			}
			continue;
		}
		if (quote === '"') {
			if (ch === '\\') {
				i += 1;
				continue;
			}
			if (ch === '"') {
				quote = null;
				continue;
			}
			if (
				ch === '`' ||
				(ch === '$' && (text[i + 1] === '(' || text[i + 1] === '{' || text[i + 1] === '['))
			) {
				return { forbiddenSyntax: true, operators };
			}
			continue;
		}
		if (ch === '\\') {
			i += 1;
			continue;
		}
		if (ch === '`') return { forbiddenSyntax: true, operators };
		if (ch === '$' && text[i + 1] === "'") {
			quote = "'";
			ansiC = true;
			i += 1;
			continue;
		}
		if (
			ch === '$' &&
			(text[i + 1] === '(' || text[i + 1] === '{' || text[i + 1] === '[')
		) {
			return { forbiddenSyntax: true, operators };
		}
		if (ch === "'") {
			quote = "'";
			ansiC = false;
			continue;
		}
		if (ch === '"') {
			quote = '"';
			continue;
		}
		if (ch === '<' || ch === '>') {
			return { forbiddenSyntax: true, operators };
		}
		if (ch === ';' || ch === '|' || ch === '&') {
			let op = ch;
			if ((ch === '&' && text[i + 1] === '&') || (ch === '|' && text[i + 1] === '|')) {
				op += text[i + 1];
			}
			const start = i;
			const end = i + op.length;
			operators.push({ op, start, end });
			i = end - 1;
		}
	}
	return { forbiddenSyntax: false, operators };
}

function scanShellWord(
	text: string,
	start: number
): { end: number; unclosedQuote: boolean } {
	let i = start;
	let quote: "'" | '"' | '`' | null = null;
	let ansiC = false;
	while (i < text.length) {
		const ch = text[i];
		if (quote === "'") {
			if (ansiC) {
				if (ch === '\\') {
					i += 2;
					continue;
				}
				if (ch === "'") {
					quote = null;
					ansiC = false;
				}
				i += 1;
				continue;
			}
			if (ch === "'") {
				if (text[i + 1] === "'") {
					i += 2;
					continue;
				}
				quote = null;
			}
			i += 1;
			continue;
		}
		if (quote === '"' || quote === '`') {
			if (ch === '\\') {
				i += 2;
				continue;
			}
			if (ch === quote) quote = null;
			i += 1;
			continue;
		}
		if (ch === '\\') {
			i += 2;
			continue;
		}
		if (ch === '$' && text[i + 1] === "'") {
			quote = "'";
			ansiC = true;
			i += 2;
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			quote = ch;
			ansiC = false;
			i += 1;
			continue;
		}
		if (/[ \t\r]/.test(ch) || ';|&<>(){}'.includes(ch)) break;
		i += 1;
	}
	return { end: i, unclosedQuote: quote !== null };
}

/**
 * A shell segment after a control operator is safe only when it consists of
 * complete assignments (or diagnostic CLI flags) and contains no command.
 * Anything that can execute a program or redirection fails closed.
 */
function isSafeShellContinuationSegment(segment: string): boolean {
	let pos = 0;
	let sawToken = false;
	const skipWhitespace = () => {
		while (pos < segment.length && /[ \t\r]/.test(segment[pos])) pos += 1;
	};
	skipWhitespace();
	if (pos >= segment.length) return false;
	while (pos < segment.length) {
		skipWhitespace();
		if (pos >= segment.length) break;
		const ch = segment[pos];
		if ('<>(){}'.includes(ch)) return false;
		if (looksLikeCliFlagAt(segment, pos)) {
			const flag = scanShellWord(segment, pos);
			if (flag.unclosedQuote || flag.end === pos) return false;
			pos = flag.end;
			sawToken = true;
			skipWhitespace();
			if (pos < segment.length) {
				const next = segment[pos];
				const startsFlag = looksLikeCliFlagAt(segment, pos);
				const startsAssignment =
					/^[A-Za-z_][A-Za-z0-9_]*(?:\+)?=/.test(segment.slice(pos)) &&
					!startsFlag;
				if (!startsFlag && !startsAssignment && !'<>(){}'.includes(next)) {
					const arg = scanShellWord(segment, pos);
					if (arg.unclosedQuote || arg.end === pos) return false;
					pos = arg.end;
				}
			}
			continue;
		}
		if (/^[A-Za-z_][A-Za-z0-9_]*(?:\+)?=/.test(segment.slice(pos))) {
			const equals = segment.indexOf('=', pos);
			const valueStart = equals + 1;
			const value = scanShellWord(segment, valueStart);
			if (value.unclosedQuote) return false;
			pos = value.end;
			sawToken = true;
			continue;
		}
		return false;
	}
	return sawToken;
}

const shellCommandWords = new Set([
	'[',
	'[[',
	'.',
	':',
	'alias',
	'apt',
	'apt-get',
	'awk',
	'base32',
	'base64',
	'bash',
	'bg',
	'bind',
	'break',
	'builtin',
	'busybox',
	'cat',
	'cc',
	'cd',
	'chgrp',
	'chmod',
	'chown',
	'chroot',
	'clear',
	'cmp',
	'column',
	'comm',
	'command',
	'continue',
	'cp',
	'crontab',
	'csh',
	'curl',
	'cut',
	'dash',
	'date',
	'dd',
	'declare',
	'df',
	'diff',
	'dir',
	'dirname',
	'dirs',
	'disown',
	'docker',
	'doas',
	'done',
	'du',
	'echo',
	'ed',
	'egrep',
	'enable',
	'env',
	'esac',
	'eval',
	'exec',
	'exit',
	'expect',
	'export',
	'expr',
	'false',
	'fc',
	'fg',
	'fi',
	'file',
	'find',
	'fish',
	'fmt',
	'fold',
	'for',
	'free',
	'function',
	'gawk',
	'gcc',
	'getopts',
	'git',
	'gpg',
	'grep',
	'gunzip',
	'gzip',
	'halt',
	'head',
	'help',
	'hexdump',
	'history',
	'hostname',
	'htop',
	'id',
	'if',
	'ifconfig',
	'info',
	'install',
	'ip',
	'iptables',
	'java',
	'jobs',
	'join',
	'journalctl',
	'kill',
	'killall',
	'ksh',
	'kubectl',
	'launchctl',
	'let',
	'ln',
	'local',
	'logger',
	'ls',
	'lsof',
	'lua',
	'mail',
	'make',
	'man',
	'mapfile',
	'md5sum',
	'mkdir',
	'mktemp',
	'more',
	'mount',
	'mv',
	'nc',
	'ncat',
	'netcat',
	'netstat',
	'nft',
	'nice',
	'nl',
	'nohup',
	'node',
	'npm',
	'npx',
	'nsenter',
	'od',
	'openssl',
	'parallel',
	'paste',
	'patch',
	'perl',
	'php',
	'pkill',
	'podman',
	'popd',
	'poweroff',
	'printenv',
	'printf',
	'ps',
	'pushd',
	'pwd',
	'python',
	'python3',
	'read',
	'readarray',
	'readlink',
	'readonly',
	'realpath',
	'reboot',
	'return',
	'rev',
	'rm',
	'rmdir',
	'route',
	'rsync',
	'ruby',
	'rustc',
	'scp',
	'script',
	'sed',
	'select',
	'seq',
	'service',
	'set',
	'setsid',
	'sftp',
	'sh',
	'sha256sum',
	'shift',
	'shuf',
	'shutdown',
	'sleep',
	'socat',
	'sort',
	'split',
	'source',
	'ss',
	'ssh',
	'stat',
	'strings',
	'stty',
	'su',
	'sudo',
	'systemctl',
	'tac',
	'tail',
	'tar',
	'tee',
	'telnet',
	'test',
	'then',
	'time',
	'timeout',
	'tmux',
	'top',
	'touch',
	'tr',
	'trap',
	'true',
	'truncate',
	'tty',
	'type',
	'ulimit',
	'umask',
	'umount',
	'unalias',
	'uname',
	'uniq',
	'unset',
	'unshare',
	'unzip',
	'until',
	'vi',
	'vim',
	'wait',
	'wall',
	'watch',
	'wc',
	'wget',
	'whence',
	'whereis',
	'which',
	'while',
	'whoami',
	'write',
	'xargs',
	'xxd',
	'yes',
	'zcat',
	'zip',
	'zsh'
]);

// Commands that are also ordinary prose words. A plain alphabetic sentence
// beginning with one of these is treated as a diagnostic message unless it
// also contains shell-only syntax markers.
const proseAmbiguousShellCommandWords = new Set([
	'timeout',
	'file',
	'test',
	'date',
	'id',
	'service',
	'install',
	'sleep',
	'read',
	'return',
	'wait',
	// Ordinary diagnostic/prose words that also happen to be shell commands or
	// builtins. They remain executable when shell markers or command-shaped
	// arguments (flags, paths, quoting, escapes, substitutions) are present.
	'write',
	'make',
	'source',
	'info',
	'help',
	'history',
	'jobs',
	'type',
	'false',
	'true',
	'free',
	'stat',
	'mail',
	'more',
	'yes',
	'clear',
	'top',
	'mount',
	'umount',
	'touch',
	'patch',
	'diff',
	'alias',
	'shift',
	'exit',
	'break',
	'continue',
	'set',
	'unset',
	'local',
	'man',
	'logger',
	'kill',
	'killall',
	'reboot',
	'shutdown',
	'halt',
	'poweroff',
	'bind',
	'enable',
	'command',
	'builtin',
	'time',
	'watch',
	'script',
	'parallel',
	'exec',
	// Common English words that are also shell utilities. They remain
	// executable unless paired with diagnostic/status prose (or shell
	// markers), so arbitrary operands still fail closed.
	'head',
	'tail',
	'sort',
	'cut',
	'tr',
	'wc',
	'seq',
	'hostname',
	'dirname',
	'realpath',
	'readlink',
	'fold',
	'fmt',
	'nl',
	'paste',
	'join',
	'comm',
	'split',
	'uniq',
	'shuf',
	'column',
	// Shell control/reserved words are never standalone nested executable
	// tokens in diagnostic prose; actual shell constructs still fail closed
	// through markers/operators and arbitrary operands.
	'if',
	'then',
	'else',
	'elif',
	'fi',
	'for',
	'while',
	'until',
	'do',
	'done',
	'case',
	'esac',
	'in',
	'select',
	'function'
]);

// Output, execution, interpreter, and file-reading commands are unambiguous
// executable commands even when their arguments are plain words.
const highRiskShellCommandWords = new Set(
	[...shellCommandWords].filter((word) => !proseAmbiguousShellCommandWords.has(word))
);
for (const command of [
	'jq',
	'yq',
	'stdbuf',
	'rg',
	'ag',
	'ack',
	'bat',
	'fold',
	'fmt',
	'nl',
	'column',
	'paste',
	'join',
	'comm',
	'split',
	'csplit',
	'shuf',
	'uniq',
	'less',
	'view',
	'nano',
	'emacs',
	'go',
	'cargo',
	'bun',
	'deno',
	'ts-node'
]) {
	if (!proseAmbiguousShellCommandWords.has(command)) {
		highRiskShellCommandWords.add(command);
	}
}

interface ShellWrapperSpec {
	shortOptionsWithArg?: string;
	longOptionsWithArg?: string[];
	shortCommandOptions?: string;
	longCommandOptions?: string[];
	operandsBeforeCommand?:
		| number
		| ((seenShort: Set<string>, seenLong: Set<string>) => number);
}

// Execution wrappers and interpreter launchers. Their leading options and
// required operands are unwrapped so command recognition reaches the nested
// command instead of relying on a finite top-level allowlist.
const shellWrapperSpecs: Record<string, ShellWrapperSpec> = {
	builtin: {},
	command: {},
	exec: {},
	nohup: {},
	setsid: {},
	time: {},
	coproc: {},
	chronic: {},
	eatmydata: {},
	unbuffer: { shortOptionsWithArg: 'p' },
	fakeroot: { shortOptionsWithArg: 'u' },
	'fakeroot-sysv': { shortOptionsWithArg: 'u' },
	'fakeroot-tcp': { shortOptionsWithArg: 'u' },
	perf: {},
	torsocks: {},
	proxychains: {},
	proxychains4: {},
	bwrap: {},
	chpst: {},
	softlimit: {},
	env: {
		shortOptionsWithArg: 'uCSa',
		longOptionsWithArg: ['unset', 'chdir', 'split-string', 'argv0']
	},
	nice: { shortOptionsWithArg: 'n', longOptionsWithArg: ['adjustment'] },
	chroot: { longOptionsWithArg: ['groups', 'userspec'], operandsBeforeCommand: 1 },
	watch: { shortOptionsWithArg: 'n', longOptionsWithArg: ['interval'] },
	xargs: {
		shortOptionsWithArg: 'adEILnPs',
		longOptionsWithArg: [
			'arg-file',
			'delimiter',
			'eof',
			'replace',
			'max-lines',
			'max-args',
			'max-procs',
			'max-chars'
		]
	},
	sudo: {
		shortOptionsWithArg: 'ugpChDRTtU',
		longOptionsWithArg: [
			'user',
			'group',
			'prompt',
			'close-from',
			'chdir',
			'chroot',
			'command-timeout',
			'host',
			'other-user',
			'type'
		]
	},
	doas: { shortOptionsWithArg: 'uC' },
	stdbuf: { shortOptionsWithArg: 'ioe', longOptionsWithArg: ['input', 'output', 'error'] },
	runuser: { shortOptionsWithArg: 'ugGc' },
	ionice: { shortOptionsWithArg: 'cnp', longOptionsWithArg: ['class', 'classdata', 'pid'] },
	taskset: {
		shortOptionsWithArg: 'c',
		longOptionsWithArg: ['cpu-list'],
		operandsBeforeCommand: (seenShort, seenLong) =>
			seenShort.has('c') || seenLong.has('cpu-list') ? 0 : 1
	},
	flock: {
		shortOptionsWithArg: 'wE',
		shortCommandOptions: 'c',
		longOptionsWithArg: ['timeout', 'conflict-exit-code'],
		longCommandOptions: ['command'],
		operandsBeforeCommand: 1
	},
	setpriv: {
		longOptionsWithArg: [
			'reuid',
			'regid',
			'groups',
			'inh-caps',
			'ambient-caps',
			'bounding-set'
		]
	},
	script: {
		shortOptionsWithArg: 'cEIOBTm',
		shortCommandOptions: 'c',
		longOptionsWithArg: ['command', 'echo', 'log-in', 'log-out', 'timing'],
		longCommandOptions: ['command']
	},
	parallel: {
		shortOptionsWithArg: 'jS',
		longOptionsWithArg: ['jobs', 'sshloginfile']
	},
	chrt: {
		shortOptionsWithArg: 'epm',
		longOptionsWithArg: ['pid', 'sched-priority', 'sched-runtime', 'sched-deadline', 'sched-period']
	},
	setarch: { longOptionsWithArg: ['uname', 'personality'] },
	strace: {
		shortOptionsWithArg: 'eopsuEIOXPa',
		longOptionsWithArg: [
			'expr',
			'output',
			'trace',
			'status',
			'signal',
			'user',
			'env',
			'interruptible',
			'open',
			'write',
			'read',
			'path'
		]
	},
	ltrace: { shortOptionsWithArg: 'efosuDFn' },
	'xvfb-run': { shortOptionsWithArg: 'aefhnswe' },
	'dbus-run-session': {},
	linux64: {},
	linux32: {},
	linux16: {},
	numactl: {
		longOptionsWithArg: [
			'interleave',
			'preferred',
			'membind',
			'cpunodebind',
			'physcpubind',
			'weighted-interleave'
		]
	},
	'systemd-inhibit': {
		shortOptionsWithArg: 'w',
		longOptionsWithArg: ['what', 'who', 'why', 'mode']
	},
	'systemd-run': {
		shortOptionsWithArg: 'pEuM',
		longOptionsWithArg: [
			'unit',
			'description',
			'slice',
			'property',
			'setenv',
			'working-directory',
			'uid',
			'gid',
			'machine',
			'service-type',
			'path',
			'socket-path',
			'timer-property'
		]
	},
	'systemd-cat': {
		shortOptionsWithArg: 't',
		longOptionsWithArg: [
			'identifier',
			'priority',
			'stderr-prefix',
			'level-prefix',
			'namespace'
		]
	},
	firejail: { shortOptionsWithArg: 'cHp' },
	proot: { shortOptionsWithArg: 'rRwbq0' },
	openvt: { shortOptionsWithArg: 'csw' },
	caffeinate: { shortOptionsWithArg: 'tw' },
	's6-setuidgid': { operandsBeforeCommand: 1 },
	's6-envuidgid': { operandsBeforeCommand: 1 },
	uv: { operandsBeforeCommand: 1 },
	poetry: { operandsBeforeCommand: 1 },
	pipenv: { operandsBeforeCommand: 1 },
	pdm: { operandsBeforeCommand: 1 },
	hatch: { operandsBeforeCommand: 1 },
	yarn: { operandsBeforeCommand: 1 },
	pnpm: { operandsBeforeCommand: 1 },
	corepack: { operandsBeforeCommand: 1 },
	bundle: { operandsBeforeCommand: 1 },
	composer: { operandsBeforeCommand: 1 }
};

const commonFilesystemRootSegments = new Set([
	'bin',
	'sbin',
	'usr',
	'proc',
	'etc',
	'tmp',
	'home',
	'opt',
	'var',
	'dev',
	'lib',
	'lib32',
	'lib64',
	'mnt',
	'media',
	'root',
	'run',
	'sys',
	'boot',
	'srv',
	'snap'
]);

// Slash-separated diagnostics are only prose when every segment fits this
// explicit structural vocabulary/pattern. Unknown words, filesystem roots,
// and path markers stay executable paths regardless of trailing status words.
const slashProseSegments = new Set([
	'api',
	'tasks',
	'task',
	'users',
	'user',
	'profile',
	'profiles',
	'request',
	'requests',
	'response',
	'status',
	'read',
	'write',
	'execute',
	'exec',
	'run',
	'input',
	'output',
	'client',
	'server',
	'protocol',
	'http',
	'https',
	'tcp',
	'ip',
	'udp',
	'dns',
	'icmp',
	'tls',
	'ssl',
	'ssh',
	'sftp',
	'ftp',
	'smtp',
	'imap',
	'pop',
	'pop3',
	'grpc',
	'rest',
	'json',
	'xml',
	'yaml',
	'html',
	'css',
	'ws',
	'websocket',
	'network',
	'connection',
	'socket',
	'port',
	'address',
	'route',
	'health',
	'live',
	'ready',
	'metrics',
	'events',
	'event',
	'config',
	'settings',
	'service',
	'services',
	'node',
	'nodes',
	'host',
	'hosts',
	'vm',
	'vms',
	'error',
	'errors',
	'warning',
	'warn',
	'info',
	'debug',
	'trace',
	'ok',
	'failed',
	'success',
	'pending',
	'complete',
	'done',
	'get',
	'post',
	'put',
	'patch',
	'head',
	'options',
	'delete',
	'start',
	'stop',
	'restart',
	'reload',
	'open',
	'close',
	'load',
	'save',
	'create',
	'update',
	'fetch',
	'send',
	'receive',
	'upload',
	'download',
	'connect',
	'disconnect',
	'primary',
	'replica',
	'leader',
	'follower',
	'pass',
	'fail',
	'yes',
	'no',
	'on',
	'off',
	'up',
	'down',
	'in',
	'out',
	'true',
	'false',
	'key',
	'value',
	'name',
	'path',
	'to',
	'file',
	'src',
	'foo',
	'bar',
	'only',
	'main',
	'access',
	'validation',
	'handling',
	'networking',
	'testing',
	'communication',
	'operations'
]);

const slashProseDiagnosticKeyPrefixes = new Set([
	'error',
	'errors',
	'status',
	'code',
	'result',
	'reason',
	'message',
	'msg',
	'warning',
	'warn',
	'detail',
	'details',
	'state',
	'retry'
]);

const slashProseExcludedPathParts = new Set([
	'relative',
	'mytool',
	'dir',
	'data',
	'export',
	'my',
	'tool'
]);

const slashProseFileExtensionPattern =
	/^[A-Za-z][A-Za-z0-9_-]*\.(?:go|ts|tsx|js|jsx|json|yaml|yml|toml|md|txt|conf|cfg|ini|csv|xml|html|css|rs|py|java|c|cc|cpp|h|hpp)$/i;

function isSlashProseSegmentAllowed(segment: string): boolean {
	if (!segment) return false;
	if (/^\d+$/.test(segment)) return true;
	if (/^[A-Z]$/.test(segment)) return true;
	if (/^[vV]\d+(?:\.\d+)*$/.test(segment)) return true;
	if (/^\d{1,2}:\d{2}(?::\d{2})?$/.test(segment)) return true;
	const lower = segment.toLowerCase();
	if (slashProseSegments.has(lower)) return true;
	if (/^[A-Za-z0-9]+$/.test(segment)) return false;
	if (/^[A-Za-z][A-Za-z0-9]*(?:-[A-Za-z0-9]+)+$/.test(segment)) {
		return lower.split('-').every(
			(part) =>
				part.length > 0 &&
				!slashProseExcludedPathParts.has(part) &&
				!commonFilesystemRootSegments.has(part) &&
				(slashProseSegments.has(part) || !highRiskShellCommandWords.has(part))
		);
	}
	if (slashProseFileExtensionPattern.test(segment)) {
		const base = lower.slice(0, lower.indexOf('.'));
		return (
			!slashProseExcludedPathParts.has(base) &&
			!commonFilesystemRootSegments.has(base) &&
			!highRiskShellCommandWords.has(base)
		);
	}
	return false;
}

function isUrlLikeSlashToken(token: string): boolean {
	return /^[A-Za-z][A-Za-z0-9+.-]*:\/\/[A-Za-z0-9._~:/?#@!$&*+,;=%-]+$/.test(token);
}

function isStructuralSlashProseToken(token: string): boolean {
	if (!token.includes('/')) return false;
	if (isUrlLikeSlashToken(token)) return false;
	if (/^(?:\/|\.{1,2}\/|~\/|[A-Za-z]:[\\/])/.test(token)) return false;
	const segments = token.split('/');
	if (
		segments.some(
			(segment) =>
				!segment ||
				segment === '.' ||
				segment === '..' ||
				segment.includes('..') ||
				segment.includes('\\')
		)
	) {
		return false;
	}
	const firstLower = segments[0].toLowerCase();
	if (commonFilesystemRootSegments.has(firstLower)) return false;
	if (commonFilesystemRootSegments.has(firstLower.split(':')[0] ?? firstLower)) {
		return false;
	}
	if (segments.every((segment) => /^\d{1,2}:\d{2}(?::\d{2})?$/.test(segment))) {
		return true;
	}
	const colonIndex = segments[0].indexOf(':');
	if (colonIndex >= 0) {
		const prefix = segments[0].slice(0, colonIndex).toLowerCase();
		const value = segments[0].slice(colonIndex + 1);
		const valueLower = value.toLowerCase();
		return (
			slashProseDiagnosticKeyPrefixes.has(prefix) &&
			/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(value) &&
			!commonFilesystemRootSegments.has(valueLower) &&
			!slashProseExcludedPathParts.has(valueLower) &&
			segments.slice(1).every((segment) => isSlashProseSegmentAllowed(segment))
		);
	}
	return segments.every((segment) => isSlashProseSegmentAllowed(segment));
}

function isExecutablePathToken(token: string): boolean {
	if (isUrlLikeSlashToken(token)) return false;
	if (!token.includes('/')) return false;
	return !isStructuralSlashProseToken(token);
}

interface ShellWrapperInvocation {
	nestedWords: DecodedShellWord[];
	commandWords: DecodedShellWord[];
}

function resolveShellWrapperInvocation(
	words: DecodedShellWord[]
): ShellWrapperInvocation | null {
	if (words.length === 0) return null;
	const wrapperName = words[0].decoded.toLowerCase();
	if (!Object.prototype.hasOwnProperty.call(shellWrapperSpecs, wrapperName)) return null;
	const spec = shellWrapperSpecs[wrapperName];
	let index = 1;
	const seenShort = new Set<string>();
	const seenLong = new Set<string>();
	let commandWords: DecodedShellWord[] = [];
	const captureCommandString = (value: string) => {
		if (value.trim()) commandWords = readDecodedShellWords(value);
	};
	while (index < words.length) {
		const value = words[index].decoded;
		if (value === '--') {
			index += 1;
			break;
		}
		if (value.startsWith('--') && value.length > 2) {
			const equalsIndex = value.indexOf('=');
			const name = equalsIndex === -1 ? value.slice(2) : value.slice(2, equalsIndex);
			const attached = equalsIndex === -1 ? null : value.slice(equalsIndex + 1);
			if (spec.longCommandOptions?.includes(name)) {
				if (attached !== null) {
					captureCommandString(attached);
				} else if (index + 1 < words.length) {
					captureCommandString(words[index + 1].decoded);
					index += 1;
				}
				seenLong.add(name);
				index += 1;
				continue;
			}
			if (spec.longOptionsWithArg?.includes(name)) {
				seenLong.add(name);
				if (attached === null && index + 1 < words.length) index += 1;
				index += 1;
				continue;
			}
			index += 1;
			continue;
		}
		if (value.startsWith('-') && value.length > 1) {
			const flags = value.slice(1);
			let consumedNext = false;
			for (let flagIndex = 0; flagIndex < flags.length; flagIndex += 1) {
				const flag = flags[flagIndex];
				if (spec.shortCommandOptions?.includes(flag)) {
					seenShort.add(flag);
					const attached = flags.slice(flagIndex + 1);
					if (attached) {
						captureCommandString(attached);
					} else if (index + 1 < words.length) {
						captureCommandString(words[index + 1].decoded);
						consumedNext = true;
					}
					break;
				}
				if (spec.shortOptionsWithArg?.includes(flag)) {
					seenShort.add(flag);
					if (flagIndex === flags.length - 1 && index + 1 < words.length) {
						consumedNext = true;
					}
					break;
				}
			}
			index += consumedNext ? 2 : 1;
			continue;
		}
		break;
	}
	const preOperands =
		typeof spec.operandsBeforeCommand === 'function'
			? spec.operandsBeforeCommand(seenShort, seenLong)
			: (spec.operandsBeforeCommand ?? 0);
	index += preOperands;
	return {
		nestedWords: index < words.length ? words.slice(index) : [],
		commandWords
	};
}

interface DecodedShellWord {
	raw: string;
	decoded: string;
	end: number;
	unclosedQuote: boolean;
	hadQuote: boolean;
	hadEscape: boolean;
	hadSubstitution: boolean;
}

/**
 * Decode one shell word with quote removal, adjacent quote concatenation,
 * backslash escapes, ANSI-C `$'...'` escapes, and locale `$"..."` quoting.
 */
function readDecodedShellWord(text: string, start: number): DecodedShellWord | null {
	if (start >= text.length) return null;
	if (/\s/.test(text[start]) || ';|&<>(){}'.includes(text[start])) return null;
	let i = start;
	let decoded = '';
	let unclosedQuote = false;
	let hadQuote = false;
	let hadEscape = false;
	let hadSubstitution = false;
	while (i < text.length) {
		const ch = text[i];
		if (/\s/.test(ch) || ';|&<>(){}'.includes(ch)) break;
		if (ch === '\\') {
			hadEscape = true;
			if (i + 1 >= text.length) {
				i += 1;
				break;
			}
			const next = text[i + 1];
			if (next === '\n') {
				i += 2;
				continue;
			}
			if (next === '\r' && text[i + 2] === '\n') {
				i += 3;
				continue;
			}
			decoded += next;
			i += 2;
			continue;
		}
		if (ch === '$' && text[i + 1] === "'") {
			hadQuote = true;
			let j = i + 2;
			let rawContent = '';
			let closed = false;
			while (j < text.length) {
				const c = text[j];
				if (c === '\\' && j + 1 < text.length) {
					rawContent += c + text[j + 1];
					j += 2;
					continue;
				}
				if (c === "'") {
					closed = true;
					j += 1;
					break;
				}
				rawContent += c;
				j += 1;
			}
			decoded += decodeAnsiCShellWord(rawContent);
			if (!closed) unclosedQuote = true;
			i = j;
			continue;
		}
		if (ch === '"' || (ch === '$' && text[i + 1] === '"')) {
			hadQuote = true;
			i += ch === '$' ? 2 : 1;
			let closed = false;
			while (i < text.length) {
				const c = text[i];
				if (c === '\\') {
					if (i + 1 >= text.length) {
						i += 1;
						break;
					}
					const next = text[i + 1];
					if (next === '\n') {
						i += 2;
						continue;
					}
					if (next === '\r' && text[i + 2] === '\n') {
						i += 3;
						continue;
					}
					if (next === '$' || next === '`' || next === '"' || next === '\\') {
						hadEscape = true;
						decoded += next;
					} else {
						decoded += '\\' + next;
					}
					i += 2;
					continue;
				}
				if (c === '"') {
					closed = true;
					i += 1;
					break;
				}
				if (
					c === '`' ||
					(c === '$' && (text[i + 1] === '(' || text[i + 1] === '{' || text[i + 1] === '['))
				) {
					hadSubstitution = true;
				}
				decoded += c;
				i += 1;
			}
			if (!closed) unclosedQuote = true;
			continue;
		}
		if (ch === "'") {
			hadQuote = true;
			i += 1;
			let closed = false;
			while (i < text.length) {
				if (text[i] === "'") {
					closed = true;
					i += 1;
					break;
				}
				decoded += text[i];
				i += 1;
			}
			if (!closed) unclosedQuote = true;
			continue;
		}
		if (ch === '`') {
			hadQuote = true;
			hadSubstitution = true;
			i += 1;
			let closed = false;
			while (i < text.length) {
				const c = text[i];
				if (c === '\\' && i + 1 < text.length) {
					decoded += c + text[i + 1];
					i += 2;
					continue;
				}
				if (c === '`') {
					closed = true;
					i += 1;
					break;
				}
				decoded += c;
				i += 1;
			}
			if (!closed) unclosedQuote = true;
			continue;
		}
		if (
			ch === '$' &&
			(text[i + 1] === '(' ||
				text[i + 1] === '{' ||
				text[i + 1] === '[' ||
				/[A-Za-z0-9_@*#?!$-]/.test(text[i + 1] ?? ''))
		) {
			hadSubstitution = true;
		}
		decoded += ch;
		i += 1;
	}
	return {
		raw: text.slice(start, i),
		decoded,
		end: i,
		unclosedQuote,
		hadQuote,
		hadEscape,
		hadSubstitution
	};
}

function readDecodedShellWords(text: string): DecodedShellWord[] {
	const words: DecodedShellWord[] = [];
	let pos = 0;
	while (pos < text.length) {
		while (pos < text.length && /[ \t\r\n]/.test(text[pos])) pos += 1;
		if (pos >= text.length) break;
		if (text[pos] === '#') break;
		const word = readDecodedShellWord(text, pos);
		if (!word) break;
		words.push(word);
		pos = word.end;
	}
	return words;
}

const safeDiagnosticTailWords = new Set([
	'failed',
	'failure',
	'error',
	'ok',
	'success',
	'succeeded',
	'pending',
	'completed',
	'cancelled',
	'canceled',
	'timeout',
	'retry',
	'yes',
	'no',
	'denied',
	'unavailable',
	'unknown',
	'stale',
	'running',
	'accepted',
	'rejected',
	'occurred'
]);

// Safely recognizable diagnostic/status vocabulary allowed after a word that
// is both an ordinary English word and a shell command. Arbitrary operands
// (such as `secretvalue`) are deliberately absent so they fail closed.
const safeDiagnosticProseWords = new Set([
	...safeDiagnosticTailWords,
	'ready',
	'complete',
	'done',
	'active',
	'inactive',
	'disabled',
	'enabled',
	'valid',
	'invalid',
	'missing',
	'found',
	'not',
	'interrupted',
	'aborted',
	'refused',
	'unreachable',
	'disconnected',
	'connected',
	'dropped',
	'ignored',
	'warning',
	'warn',
	'fatal',
	'critical',
	'debug',
	'info',
	'notice',
	'verbose',
	'empty',
	'full',
	'low',
	'high',
	'slow',
	'fast',
	'exceeded',
	'limit',
	'limited',
	'mismatch',
	'positive',
	'negative',
	'false',
	'true',
	'needed',
	'required',
	'optional',
	'unsupported',
	'supported',
	'expired',
	'waiting',
	'loading',
	'starting',
	'stopping',
	'stopped',
	'started',
	'shutting',
	'down',
	'up',
	'offline',
	'online',
	'off',
	'healthy',
	'unhealthy',
	'degraded',
	'busy',
	'idle',
	'locked',
	'unlocked',
	'open',
	'closed',
	'readable',
	'writable',
	'permission',
	'access',
	'conflict',
	'corrupt',
	'corrupted',
	'malformed',
	'unexpected',
	'expected',
	'for',
	'to',
	'from',
	'at',
	'in',
	'on',
	'of',
	'the',
	'a',
	'an',
	'is',
	'are',
	'was',
	'were',
	'be',
	'been',
	'by',
	'with',
	'without',
	'and',
	'or',
	'while',
	'when',
	'after',
	'before',
	'due',
	'because',
	'please',
	'try',
	'again',
	'later',
	'now',
	'host',
	'hosts',
	'node',
	'server',
	'service',
	'connection',
	'request',
	'response',
	'task',
	'operation',
	'process',
	'command',
	'file',
	'path',
	'resource',
	'memory',
	'disk',
	'cpu',
	'network',
	'socket',
	'port',
	'address',
	'route',
	'certificate',
	'tls',
	'ssl',
	'http',
	'api',
	'status',
	'data',
	'output',
	'input',
	'log',
	'logs',
	'order',
	'example',
	'examples',
	'read',
	'write',
	'connect',
	'resolve',
	'lookup',
	'parse',
	'close',
	'load',
	'save',
	'start',
	'stop',
	'create',
	'delete',
	'update',
	'list',
	'get',
	'set',
	'export',
	'declare',
	'typeset',
	'readonly',
	'run',
	'exec',
	'execute'
]);

// Status/error vocabulary that distinguishes diagnostics from arbitrary file
// or command operands (`head data`, `more data`, `diff data output`). A
// prose-ambiguous command is preserved only when every operand is safe prose
// vocabulary and at least one operand carries diagnostic status/error meaning.
const diagnosticStatusProseWords = new Set([
	'failed',
	'failure',
	'error',
	'ok',
	'success',
	'succeeded',
	'pending',
	'completed',
	'cancelled',
	'canceled',
	'timeout',
	'retry',
	'denied',
	'unavailable',
	'unknown',
	'stale',
	'running',
	'accepted',
	'rejected',
	'ready',
	'complete',
	'done',
	'active',
	'inactive',
	'disabled',
	'enabled',
	'valid',
	'invalid',
	'missing',
	'found',
	'occurred',
	'interrupted',
	'aborted',
	'refused',
	'unreachable',
	'disconnected',
	'connected',
	'dropped',
	'ignored',
	'warning',
	'warn',
	'fatal',
	'critical',
	'notice',
	'empty',
	'full',
	'low',
	'high',
	'slow',
	'fast',
	'exceeded',
	'limit',
	'limited',
	'mismatch',
	'positive',
	'negative',
	'needed',
	'required',
	'optional',
	'unsupported',
	'supported',
	'expired',
	'waiting',
	'loading',
	'starting',
	'stopping',
	'stopped',
	'started',
	'shutting',
	'down',
	'up',
	'offline',
	'online',
	'off',
	'healthy',
	'unhealthy',
	'degraded',
	'busy',
	'idle',
	'locked',
	'unlocked',
	'open',
	'closed',
	'readable',
	'writable',
	'conflict',
	'corrupt',
	'corrupted',
	'malformed',
	'unexpected',
	'expected'
]);

const diagnosticFileOperandProseWords = new Set([
	'data',
	'info',
	'status',
	'output',
	'input',
	'log',
	'logs',
	'file',
	'path'
]);

const nonOperandProseWords = new Set([
	...diagnosticFileOperandProseWords,
	'files',
	'paths',
	'source',
	'sources',
	'text',
	'contents'
]);

const safeDiagnosticProseOperandPhrases: ReadonlyArray<ReadonlyArray<string>> = [
	['info', 'needed'],
	['log', 'missing']
];

const reservedProseGrammarWords = new Set([
	'if',
	'then',
	'else',
	'elif',
	'fi',
	'for',
	'while',
	'until',
	'do',
	'done',
	'case',
	'esac',
	'in',
	'select',
	'function'
]);

function isShellCliFlagToken(token: string): boolean {
	return /^--?[A-Za-z0-9]/.test(token) || token === '--';
}

function isPlainProseToken(token: string, allowCurrency: boolean): boolean {
	if (allowCurrency && /^\$\d+(?:[.,;:]?)$/.test(token)) return true;
	return /^[A-Za-z]+(?:['’][A-Za-z]+)?[.,;:!?]?$/.test(token);
}

function normalizeProseToken(token: string): string | null {
	if (!/^[A-Za-z]+(?:['’][A-Za-z]+)?[.,;:!?]?$/.test(token)) return null;
	return token.replace(/[.,;:!?]+$/, '').toLowerCase();
}

function tokensArePlainProse(words: DecodedShellWord[], allowCurrency: boolean): boolean {
	return words.every((word) => isPlainProseToken(word.decoded, allowCurrency));
}

function isSafeDiagnosticProseInvocation(
	words: DecodedShellWord[],
	allowCurrency: boolean
): boolean {
	if (words.length === 0) return false;
	if (words.length === 1) return true;
	const operands: string[] = [];
	for (let index = 1; index < words.length; index += 1) {
		const token = words[index].decoded;
		if (allowCurrency && /^\$\d+(?:[.,;:]?)$/.test(token)) continue;
		const normalized = normalizeProseToken(token);
		if (!normalized) return false;
		operands.push(normalized);
	}
	if (
		safeDiagnosticProseOperandPhrases.some(
			(phrase) =>
				phrase.length === operands.length &&
				phrase.every((word, index) => operands[index] === word)
		)
	) {
		return true;
	}
	let hasDiagnosticStatus = false;
	for (const normalized of operands) {
		// File-like nouns (`data`, `info`, `status`, `output`, `log`, ...)
		// must not become safe operands merely because a status word is also
		// present (`head data failed` is still a file-reading command).
		if (nonOperandProseWords.has(normalized)) return false;
		if (!safeDiagnosticProseWords.has(normalized)) return false;
		if (diagnosticStatusProseWords.has(normalized)) hasDiagnosticStatus = true;
	}
	return hasDiagnosticStatus;
}

// Prose nouns that may follow a structural slash-prose token without turning
// it back into an executable path. This intentionally excludes file-like
// operands (`data`, `file`, `path`, ...) and arbitrary words/secrets.
const slashProseFollowingWords = new Set([
	...safeDiagnosticProseWords,
	'test',
	'handshake',
	'validation',
	'handling',
	'networking',
	'testing',
	'communication',
	'operations',
	'requests'
]);

function isSafeSlashProseFollowingToken(token: string, allowCurrency: boolean): boolean {
	if (isUrlLikeSlashToken(token)) return true;
	if (isStructuralSlashProseToken(token)) return true;
	if (allowCurrency && /^\$\d+(?:[.,;:]?)$/.test(token)) return true;
	if (isShellCliFlagToken(token)) return false;
	const normalized = normalizeProseToken(token);
	if (!normalized) return false;
	if (nonOperandProseWords.has(normalized)) return false;
	return slashProseFollowingWords.has(normalized);
}

function slashProseFollowingTokensAreSafe(
	words: DecodedShellWord[],
	index: number,
	allowCurrency: boolean
): boolean {
	for (let next = index + 1; next < words.length; next += 1) {
		if (!isSafeSlashProseFollowingToken(words[next].decoded, allowCurrency)) {
			return false;
		}
	}
	return true;
}

function isStructuralSlashProseTokenSafeInContext(
	token: string,
	words: DecodedShellWord[],
	index: number,
	allowCurrency: boolean
): boolean {
	return (
		isStructuralSlashProseToken(token) &&
		slashProseFollowingTokensAreSafe(words, index, allowCurrency)
	);
}

function isSafeDiagnosticSlashOrUrlToken(token: string): boolean {
	if (isUrlLikeSlashToken(token)) return true;
	if (!token.includes('/')) return false;
	return isStructuralSlashProseToken(token);
}

function isSafeDiagnosticLabelToken(token: string): boolean {
	return /^[a-z][a-z0-9]*(?:[._][a-z0-9]+)+$/.test(token);
}

function isWrapperShapedUnknownToken(token: string): boolean {
	const core = token.replace(/[.,;:!?]+$/, '');
	if (!core) return false;
	if (/[^A-Za-z'’]/.test(core)) return true;
	const lower = core.toLowerCase();
	return (
		shellCommandWords.has(lower) ||
		shellEnvironmentBuiltinWords.has(lower) ||
		Object.prototype.hasOwnProperty.call(shellWrapperSpecs, lower)
	);
}

function isUnknownWrapperShapedToken(token: string): boolean {
	if (!isWrapperShapedUnknownToken(token)) return false;
	const core = token.replace(/[.,;:!?]+$/, '').toLowerCase();
	return (
		!shellCommandWords.has(core) &&
		!shellEnvironmentBuiltinWords.has(core) &&
		!Object.prototype.hasOwnProperty.call(shellWrapperSpecs, core)
	);
}

function isSafeNestedReadTimeoutProse(
	words: DecodedShellWord[],
	startIndex: number,
	allowCurrency: boolean
): boolean {
	const command = words[startIndex]?.decoded.toLowerCase();
	if (command !== 'read' && command !== 'timeout') return false;
	for (let index = startIndex + 1; index < words.length; index += 1) {
		const token = words[index].decoded;
		if (allowCurrency && /^\$\d+(?:[.,;:]?)$/.test(token)) continue;
		const normalized = normalizeProseToken(token);
		if (!normalized) return false;
		const allowedReadConfig = command === 'read' && normalized === 'config';
		if (!safeDiagnosticProseWords.has(normalized) && !allowedReadConfig) return false;
		if (
			diagnosticFileOperandProseWords.has(normalized) &&
			!(command === 'read' && normalized === 'file') &&
			!allowedReadConfig
		) {
			return false;
		}
	}
	return true;
}

function nestedInvocationIsUnsafe(
	words: DecodedShellWord[],
	startIndex: number,
	allowCurrency: boolean
): boolean {
	const first = words[startIndex];
	if (!first) return false;
	const decoded = first.decoded;
	if (!decoded) return false;
	if (isExecutablePathToken(decoded)) return true;
	if (
		isStructuralSlashProseToken(decoded) &&
		!slashProseFollowingTokensAreSafe(words, startIndex, allowCurrency)
	) {
		return true;
	}
	const colonLike = /^[A-Za-z_][A-Za-z0-9_.-]*:/.test(decoded);
	if (
		colonLike &&
		(decoded.endsWith(':') || !isWrapperShapedUnknownToken(decoded))
	) {
		return false;
	}
	const lower = decoded.toLowerCase();
	if (Object.prototype.hasOwnProperty.call(shellWrapperSpecs, lower)) return true;
	if (highRiskShellCommandWords.has(lower)) return true;
	if (proseAmbiguousShellCommandWords.has(lower)) {
		if (
			(lower === 'read' || lower === 'timeout') &&
			isSafeNestedReadTimeoutProse(words, startIndex, allowCurrency)
		) {
			return false;
		}
		return !isSafeDiagnosticProseInvocation(words.slice(startIndex), allowCurrency);
	}
	return false;
}

function wrapperPayloadIsUnsafe(
	words: DecodedShellWord[],
	wrapperIndex: number,
	allowCurrency: boolean
): boolean {
	// Unknown wrapper-shaped launchers may accept arbitrary leading operands,
	// flags, or `--` before the real command. Scan every subsequent decoded
	// token so operand prefixes cannot hide a nested high-risk command.
	for (let index = wrapperIndex + 1; index < words.length; index += 1) {
		const token = words[index].decoded;
		if (!token) continue;
		if (isShellCliFlagToken(token) || token === '--') continue;
		if (nestedInvocationIsUnsafe(words, index, allowCurrency)) return true;
	}
	return false;
}

function wordHasShellOnlyMarker(
	word: DecodedShellWord,
	allowCurrency: boolean
): boolean {
	const currencyToken =
		allowCurrency && /^\$\d+(?:[.,;:]?)$/.test(word.decoded);
	if (currencyToken) return false;
	if (
		word.unclosedQuote ||
		word.hadQuote ||
		word.hadEscape ||
		word.hadSubstitution
	) {
		return true;
	}
	const token = word.decoded;
	if (isShellCliFlagToken(token) || /^-[A-Za-z]/.test(token)) return true;
	if (/^(?:\/|\.{1,2}\/|~\/|[A-Za-z]:[\\/])/.test(token)) return true;
	return false;
}

function lineHasShellOnlyMarkers(
	line: string,
	words: DecodedShellWord[],
	allowCurrency: boolean
): boolean {
	const scan = scanShellSyntax(line);
	if (scan.forbiddenSyntax || scan.operators.length > 0) return true;
	return words.some((word) => wordHasShellOnlyMarker(word, allowCurrency));
}

interface ExecutableLineOptions {
	allowCurrency?: boolean;
}

function decodedWordsAreExecutableCommand(
	words: DecodedShellWord[],
	line: string,
	options: ExecutableLineOptions = {},
	wrapperDepth = 0
): boolean {
	if (words.length === 0) return false;
	const first = words[0];
	if (first.unclosedQuote) return true;
	if (first.decoded.includes('=')) return false;
	if (first.decoded.startsWith('-')) return false;
	if (first.decoded.length === 0) {
		return first.hadQuote || first.hadEscape || first.hadSubstitution;
	}
	if (isExecutablePathToken(first.decoded)) return true;
	const allowCurrency = options.allowCurrency === true;
	if (
		isStructuralSlashProseToken(first.decoded) &&
		!slashProseFollowingTokensAreSafe(words, 0, allowCurrency)
	) {
		return true;
	}
	if (
		/^[A-Za-z_][A-Za-z0-9_.-]*:/.test(first.decoded) &&
		(first.decoded.endsWith(':') || !isWrapperShapedUnknownToken(first.decoded))
	) {
		return false;
	}
	const lower = first.decoded.toLowerCase();
	const markers = lineHasShellOnlyMarkers(line, words, allowCurrency);
	const wrapper = resolveShellWrapperInvocation(words);
	if (wrapper) {
		// Hitting the recursion cap must fail closed instead of falling
		// through to prose classification for the outer wrapper word.
		if (wrapperDepth >= 8) return true;
		if (
			wrapper.commandWords.length > 0 &&
			decodedWordsAreExecutableCommand(wrapper.commandWords, line, options, wrapperDepth + 1)
		) {
			return true;
		}
		if (
			wrapper.nestedWords.length > 0 &&
			decodedWordsAreExecutableCommand(wrapper.nestedWords, line, options, wrapperDepth + 1)
		) {
			return true;
		}
		if (
			proseAmbiguousShellCommandWords.has(lower) &&
			!markers &&
			isSafeDiagnosticProseInvocation(words, allowCurrency)
		) {
			return false;
		}
		// A recognized execution wrapper is itself an executable command.
		return true;
	}
	if (shellEnvironmentBuiltinWords.has(lower)) {
		if (!markers && words.length > 1 && isSafeDiagnosticProseInvocation(words, allowCurrency)) {
			return false;
		}
		return true;
	}
	if (reservedProseGrammarWords.has(lower)) {
		if (markers) return true;
		if (words.length === 1) return false;
		if (
			words
				.slice(1)
				.some((word) => reservedProseGrammarWords.has(word.decoded.toLowerCase()))
		) {
			return true;
		}
		if (
			tokensArePlainProse(words, allowCurrency) ||
			isSafeDiagnosticProseInvocation(words, allowCurrency)
		) {
			return false;
		}
		return true;
	}
	if (highRiskShellCommandWords.has(lower)) return true;
	if (shellCommandWords.has(lower)) {
		if (markers) return true;
		if (proseAmbiguousShellCommandWords.has(lower)) {
			return !isSafeDiagnosticProseInvocation(words, allowCurrency);
		}
		return !tokensArePlainProse(words, allowCurrency);
	}
	if (markers) return true;
	// Unknown wrapper-shaped launcher tokens (`mystery-launcher`, `foo2`,
	// known wrappers/commands) fail closed when a later nested token starts an
	// unambiguous high-risk command or a prose-ambiguous command with unsafe
	// operands. Plain alphabetic first tokens are ordinary prose (for example
	// `failed to start node`) and are not subject to this fallback.
	if (
		isUnknownWrapperShapedToken(first.decoded) &&
		wrapperPayloadIsUnsafe(words, 0, allowCurrency)
	) {
		return true;
	}
	return false;
}

function isSafeDiagnosticTailToken(
	token: string,
	allowProse: boolean,
	allowCurrency: boolean,
	allowCommandWordProse = false
): boolean {
	if (isShellCliFlagToken(token)) return true;
	if (isSafeDiagnosticSlashOrUrlToken(token)) return true;
	const normalized = token.replace(/[.,;:!?]+$/, '');
	const lower = normalized.toLowerCase();
	if (safeDiagnosticTailWords.has(lower)) return true;
	if (allowProse && shellEnvironmentBuiltinWords.has(lower)) return true;
	if (/^[1-5]\d\d$/.test(normalized)) return true;
	if (allowCurrency && /^\$\d+(?:[.,;:]?)$/.test(token)) return true;
	if (allowProse && isSafeDiagnosticLabelToken(normalized)) {
		return allowCommandWordProse || !highRiskShellCommandWords.has(lower);
	}
	if (allowProse && /^[a-z][a-z'’-]*$/.test(normalized)) {
		return allowCommandWordProse || !highRiskShellCommandWords.has(lower);
	}
	return false;
}

function isSafeAssignmentCommandTail(firstKey: string, remainder: string): boolean {
	const tokens: DecodedShellWord[] = [];
	let pos = 0;
	while (pos < remainder.length) {
		while (pos < remainder.length && /[ \t]/.test(remainder[pos])) pos += 1;
		if (pos >= remainder.length) break;
		if (remainder[pos] === '#') break;
		const prefix = readShellAssignmentPrefixAt(remainder, pos);
		if (prefix) {
			let valueStart = prefix.valueStart;
			while (valueStart < remainder.length && /[ \t]/.test(remainder[valueStart])) {
				valueStart += 1;
			}
			if (valueStart >= remainder.length) {
				pos = remainder.length;
				break;
			}
			if (valueStart > prefix.valueStart) {
				// Whitespace after `=` means an empty assignment; do not swallow
				// the following command word as its value.
				pos = valueStart;
				continue;
			}
			const valueWord = readShellWordAt(remainder, valueStart);
			if (!valueWord) return false;
			pos = valueWord.end;
			continue;
		}
		const word = readDecodedShellWord(remainder, pos);
		if (!word) return false;
		tokens.push(word);
		pos = word.end;
	}
	if (tokens.length === 0) return true;
	if (tokens.some((token) => token.unclosedQuote)) return false;
	const firstLower = firstKey.toLowerCase();
	const firstIsDiagnostic =
		isDiagnosticFieldKey(firstKey) ||
		isSensitiveDiagnosticKey(firstKey) ||
		['path', 'status', 'message', 'msg', 'error', 'error_message', 'code', 'retry'].includes(
			firstLower
		);
	if (!firstIsDiagnostic) return false;
	const firstDecoded = tokens[0].decoded;
	if (isShellCliFlagToken(firstDecoded)) {
		return tokens.every((token) => {
			const decoded = token.decoded;
			return (
				!token.hadQuote &&
				!token.hadEscape &&
				!token.hadSubstitution &&
				(isShellCliFlagToken(decoded) ||
					(!highRiskShellCommandWords.has(decoded.toLowerCase()) &&
						!shellCommandWords.has(decoded.toLowerCase())))
			);
		});
	}
	const allowProse = true;
	const allowCurrency =
		(firstLower === 'message' || firstLower === 'msg' || firstLower === 'error_message') &&
		tokens.some((token) => /^\$\d+(?:[.,;:]?)$/.test(token.decoded));
	if (decodedWordsAreExecutableCommand(tokens, remainder, { allowCurrency })) {
		return false;
	}
	for (let index = 0; index < tokens.length; index += 1) {
		if (
			isStructuralSlashProseToken(tokens[index].decoded) &&
			!slashProseFollowingTokensAreSafe(tokens, index, allowCurrency)
		) {
			return false;
		}
	}
	for (let index = 1; index < tokens.length; index += 1) {
		if (
			isUnknownWrapperShapedToken(tokens[index].decoded) &&
			wrapperPayloadIsUnsafe(tokens, index, allowCurrency)
		) {
			return false;
		}
	}
	const allTokensSafe = tokens.every((token, index) =>
		isSafeDiagnosticTailToken(
			token.decoded,
			allowProse,
			allowCurrency,
			// Once the tail does not start with an executable command, ordinary
			// prose words that overlap command names (`for`, `file`, ...) are safe.
			index > 0
		)
	);
	if (!allTokensSafe) return false;
	if (tokens.length === 1) {
		const normalized = normalizeProseToken(tokens[0].decoded);
		if (
			normalized &&
			diagnosticFileOperandProseWords.has(normalized) &&
			!diagnosticStatusProseWords.has(normalized) &&
			!isSafeDiagnosticSlashOrUrlToken(tokens[0].decoded)
		) {
			return false;
		}
	}
	return true;
}

/**
 * Detect a shell simple-command line that starts with one or more assignments
 * followed by whitespace-separated command tail tokens (for example
 * `status=ok echo secret`). Assignment-only diagnostics remain eligible for
 * normal key/value processing.
 */
function lineHasAssignmentCommandTail(line: string): boolean {
	let pos = 0;
	while (pos < line.length && /[ \t]/.test(line[pos])) pos += 1;
	let prefix = readShellAssignmentPrefixAt(line, pos);
	if (!prefix) return false;
	const firstKey = prefix.key;
	// Known environment assignments are already classified by the env-entry
	// pass (which redacts the whole line). Only unknown/diagnostic/sensitive
	// keys need this shell-command-tail fail-closed check.
	if (isEnvKeyName(firstKey)) return false;
	while (prefix) {
		let valueStart = prefix.valueStart;
		while (valueStart < line.length && /[ \t]/.test(line[valueStart])) valueStart += 1;
		if (valueStart >= line.length) return false;
		const remainder = line.slice(valueStart);
		if (remainder.startsWith('#')) return false;
		if (
			valueStart > prefix.valueStart &&
			/^(?:"(?:[^"\\]|\\.)*"|'(?:''|[^'])*'|[A-Za-z_][A-Za-z0-9_.-]*)[ \t]*:/.test(
				remainder
			)
		) {
			return false;
		}
		if (valueStart > prefix.valueStart) {
			// Whitespace after `=` is an empty assignment. The next word is the
			// command tail (or another assignment), not this assignment's value.
			pos = valueStart;
			if (line[pos] === '#') return false;
			const nextPrefix = readShellAssignmentPrefixAt(line, pos);
			if (nextPrefix) {
				prefix = nextPrefix;
				continue;
			}
			return !isSafeAssignmentCommandTail(firstKey, line.slice(pos));
		}
		const word = readShellWordAt(line, valueStart);
		if (!word) return true;
		pos = word.end;
		while (pos < line.length && /[ \t]/.test(line[pos])) pos += 1;
		if (pos >= line.length) return false;
		if (line[pos] === '#') return false;
		const nextPrefix = readShellAssignmentPrefixAt(line, pos);
		if (nextPrefix) {
			prefix = nextPrefix;
			continue;
		}
		return !isSafeAssignmentCommandTail(firstKey, line.slice(pos));
	}
	return false;
}

type EnvLineKind = 'none' | 'options' | 'assignment' | 'command';

interface EnvTokenAnalysis {
	hasAssignment: boolean;
	hasCommand: boolean;
	malformed: boolean;
}

function analyzeEnvTokens(tokens: DecodedShellWord[], depth = 0): EnvTokenAnalysis {
	let index = 0;
	let hasAssignment = false;
	let hasCommand = false;
	let malformed = false;
	let optionsEnded = false;
	const mergeSplitString = (value: string) => {
		if (depth >= 4) {
			malformed = true;
			return;
		}
		const inner = analyzeEnvTokens(readDecodedShellWords(value), depth + 1);
		hasAssignment = hasAssignment || inner.hasAssignment;
		hasCommand = hasCommand || inner.hasCommand;
		malformed = malformed || inner.malformed;
	};
	while (index < tokens.length) {
		const token = tokens[index];
		if (token.unclosedQuote) {
			malformed = true;
			index += 1;
			continue;
		}
		const value = token.decoded;
		if (!optionsEnded) {
			if (value === '--') {
				optionsEnded = true;
				index += 1;
				continue;
			}
			if (value.startsWith('--') && value.length > 2) {
				const equalsIndex = value.indexOf('=');
				const optionName = equalsIndex === -1 ? value : value.slice(0, equalsIndex);
				const attachedValue = equalsIndex === -1 ? null : value.slice(equalsIndex + 1);
				const spec = resolveEnvLongOption(optionName);
				if (!spec) {
					malformed = true;
					index += 1;
					continue;
				}
				let optionValue = attachedValue;
				if (spec.requiresArg && optionValue === null) {
					if (index + 1 >= tokens.length || tokens[index + 1].unclosedQuote) {
						malformed = true;
						index += 1;
						continue;
					}
					index += 1;
					optionValue = tokens[index].decoded;
				}
				if (spec.splitString && optionValue !== null) mergeSplitString(optionValue);
				index += 1;
				continue;
			}
			if (value.startsWith('-') && value.length > 1) {
				const flags = value.slice(1);
				for (let flagIndex = 0; flagIndex < flags.length; flagIndex += 1) {
					const flag = flags[flagIndex];
					if (!envShortOptionsWithArg.has(flag)) continue;
					let optionValue: string;
					if (flagIndex < flags.length - 1) {
						optionValue = flags.slice(flagIndex + 1);
					} else {
						if (index + 1 >= tokens.length || tokens[index + 1].unclosedQuote) {
							malformed = true;
							break;
						}
						index += 1;
						optionValue = tokens[index].decoded;
					}
					if (flag === 'S') mergeSplitString(optionValue);
					break;
				}
				index += 1;
				continue;
			}
		}
		if (
			/^[A-Za-z_][A-Za-z0-9_]*=/.test(value) ||
			isBashFunctionEnvAssignment(value)
		) {
			hasAssignment = true;
			index += 1;
			continue;
		}
		hasCommand = true;
		break;
	}
	return { hasAssignment, hasCommand, malformed };
}

function classifyEnvCommandLine(line: string): EnvLineKind {
	const withoutMarker = line.replace(/^[ \t]*[-*][ \t]+/, '');
	let start = 0;
	while (start < withoutMarker.length && /[ \t]/.test(withoutMarker[start])) start += 1;
	if (start >= withoutMarker.length || withoutMarker[start] === '#') return 'none';
	const first = readDecodedShellWord(withoutMarker, start);
	if (!first || first.decoded !== 'env') return 'none';
	const tokens = readDecodedShellWords(withoutMarker.slice(first.end));
	const analysis = analyzeEnvTokens(tokens);
	if (analysis.hasCommand || analysis.malformed) return 'command';
	if (analysis.hasAssignment) return 'assignment';
	return 'options';
}

function jsonKeyLooksLikeShellCommand(key: string, value: unknown): boolean {
	const trimmed = key.trim();
	if (!trimmed) return false;
	const lower = trimmed.toLowerCase();
	// Preserve structured JSON environment dumps so their existing targeted
	// environment redaction still runs instead of collapsing the whole field.
	if (lower === 'env') {
		return !(value !== null && typeof value === 'object');
	}
	if (highRiskShellCommandWords.has(lower)) return true;
	if (
		shellEnvironmentBuiltinWords.has(lower) &&
		!proseAmbiguousShellCommandWords.has(lower)
	) {
		return true;
	}
	if (
		Object.prototype.hasOwnProperty.call(shellWrapperSpecs, lower) &&
		!proseAmbiguousShellCommandWords.has(lower)
	) {
		return true;
	}
	if (isExecutablePathToken(trimmed)) return true;
	// Benign structured keys may contain letters, digits, underscores,
	// hyphens, and dots (`task_id`, `my-key`, `node-id`). Mixed-case wrapper
	// and path punctuation (`My+Tool`, `My:Tool`, `Status:ok/bin/echo`) fails
	// closed regardless of case.
	if (!/^[A-Za-z0-9_][A-Za-z0-9_.-]*$/.test(trimmed)) return true;
	return false;
}

function jsonValueHasShellCommandKeys(value: unknown): boolean {
	if (Array.isArray(value)) {
		return value.some((item) => jsonValueHasShellCommandKeys(item));
	}
	if (value && typeof value === 'object') {
		for (const [key, child] of Object.entries(value as Record<string, unknown>)) {
			if (jsonKeyLooksLikeShellCommand(key, child)) return true;
			if (jsonValueHasShellCommandKeys(child)) return true;
		}
	}
	return false;
}

function validJsonObjectHasShellSyntax(text: string): boolean {
	if (scanShellSyntax(text).forbiddenSyntax) return true;
	if (text.includes('`')) return true;
	if (/\$(?:[A-Za-z_@*#?!$-]|\$|[({[]|['"])/.test(text)) return true;
	if (/[<>]\(/.test(text)) return true;
	if (text.includes('\n')) {
		try {
			const parsed = JSON.parse(text.trim());
			if (jsonValueHasShellCommandKeys(parsed)) return true;
		} catch {
			return true;
		}
	}
	return false;
}

function isValidJsonObjectText(text: string): boolean {
	const trimmed = text.trim();
	if (!trimmed.startsWith('{') || !trimmed.endsWith('}')) return false;
	try {
		const parsed = JSON.parse(trimmed);
		return parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed);
	} catch {
		return false;
	}
}

function findValidJsonObjectPrefixEnd(text: string): number | null {
	if (!text.startsWith('{')) return null;
	let depth = 0;
	let inString = false;
	let escaped = false;
	for (let index = 0; index < text.length; index += 1) {
		const ch = text[index];
		if (inString) {
			if (escaped) {
				escaped = false;
			} else if (ch === '\\') {
				escaped = true;
			} else if (ch === '"') {
				inString = false;
			}
			continue;
		}
		if (ch === '"') {
			inString = true;
			continue;
		}
		if (ch === '{') {
			depth += 1;
			continue;
		}
		if (ch === '}') {
			depth -= 1;
			if (depth === 0) {
				const prefix = text.slice(0, index + 1);
				return isValidJsonObjectText(prefix) ? index + 1 : null;
			}
		}
	}
	return null;
}

function findValidJsonObjectLineIndices(lines: string[]): Set<number> {
	const indices = new Set<number>();
	for (let start = 0; start < lines.length; start += 1) {
		const trimmed = lines[start].trim();
		if (!trimmed.startsWith('{')) continue;
		if (isValidJsonObjectText(trimmed)) {
			indices.add(start);
			continue;
		}
		let candidate = '';
		for (let end = start; end < lines.length; end += 1) {
			candidate += end === start ? lines[end] : `\n${lines[end]}`;
			if (!candidate.trimEnd().endsWith('}')) continue;
			if (isValidJsonObjectText(candidate)) {
				for (let index = start; index <= end; index += 1) indices.add(index);
				start = end;
				break;
			}
		}
	}
	return indices;
}

function lineStartsWithShellGrouping(line: string, allowJsonObject = false): boolean {
	if (allowJsonObject) return false;
	const trimmed = line.trimStart();
	if (!trimmed) return false;
	if (trimmed.startsWith('(')) return true;
	if (trimmed.startsWith('!') && !trimmed.startsWith('!!')) return true;
	if (trimmed.startsWith('{')) {
		// Only a genuinely valid JSON object is preserved; any other
		// brace-enclosed content is shell grouping and fails closed.
		return findValidJsonObjectPrefixEnd(trimmed) === null;
	}
	return false;
}

function lineHasStandaloneShellCommand(line: string, allowJsonObject = false): boolean {
	if (isYamlBlockScalarHeaderLine(line)) return false;
	const trimmed = line.trimStart();
	if (!trimmed || trimmed.startsWith('#')) return false;
	const envKind = classifyEnvCommandLine(line);
	if (envKind === 'command' || envKind === 'options') return true;
	if (envKind === 'assignment') return false;
	const builtinKind = classifyShellEnvironmentBuiltinLine(line);
	if (builtinKind === 'dump') return true;
	if (builtinKind === 'assignment' || builtinKind === 'prose') return false;
	// Assignment-led lines are handled by the dedicated assignment-tail pass
	// (including spaced `key = value` forms); do not misread the key as a
	// standalone command when its value contains quoted diagnostics.
	if (readShellAssignmentPrefixAt(line, 0)) return false;
	if (!allowJsonObject) {
		const jsonPrefixEnd = findValidJsonObjectPrefixEnd(trimmed);
		if (jsonPrefixEnd !== null) {
			const remainder = trimmed.slice(jsonPrefixEnd).trimStart();
			if (!remainder) return false;
			return (
				lineHasAssignmentCommandTail(remainder) ||
				lineHasStandaloneShellCommand(remainder)
			);
		}
	}
	if (lineStartsWithShellGrouping(line, allowJsonObject)) return true;
	const words = readDecodedShellWords(line);
	if (words.length === 0) return false;
	return decodedWordsAreExecutableCommand(words, line);
}

function valueHasDangerousShellOperators(
	value: string,
	options: DangerousAssignmentValueOptions
): boolean {
	const scan = scanShellSyntax(value);
	if (scan.forbiddenSyntax) return true;
	const trimmedStart = value.search(/\S/);
	for (let index = 0; index < scan.operators.length; index += 1) {
		const operator = scan.operators[index];
		const nextStart =
			index + 1 < scan.operators.length ? scan.operators[index + 1].start : value.length;
		const segment = value.slice(operator.end, nextStart);
		if (operator.op === '&&' || operator.op === '||') return true;
		if (operator.op === '|') {
			if (options.allowLeadingPipe && operator.start === trimmedStart) continue;
			return true;
		}
		if (operator.op === ';') {
			if (
				options.allowAnsiSemicolon &&
				/^\d+(?:$|[;:.\w=*?+-])/.test(value.slice(operator.end))
			) {
				continue;
			}
			if (!isSafeShellContinuationSegment(segment)) return true;
			continue;
		}
		if (operator.op === '&') {
			if (!isSafeShellContinuationSegment(segment)) return true;
		}
	}
	return false;
}

function hasDangerousAssignmentValueSyntax(
	value: string,
	options: DangerousAssignmentValueOptions = {}
): boolean {
	if (/\\[ \t]*$/.test(value)) return true;
	if (hasUnclosedShellQuote(value)) return true;
	const unescaped = stripShellEscapes(value);
	if (/\$['"]/.test(unescaped)) return true;
	if (/\$[\(\{\[]/.test(unescaped)) return true;
	if (/`/.test(unescaped)) return true;
	if (/<\(|>\(/.test(unescaped)) return true;
	const parameterSource = options.allowDiagnosticCurrency
		? unescaped.replace(/(^|\s)\$\d+(?=\s|$|[.,;:])/g, '$1')
		: unescaped;
	if (/\$(?:[A-Za-z_@*#?0-9!$&-])/.test(parameterSource)) return true;
	if (hasUnquotedShellGroupingSyntax(value)) return true;
	if (valueHasDangerousShellOperators(value, options)) return true;
	return false;
}

function hasUnquotedShellGroupingSyntax(value: string): boolean {
	let quote: ShellQuoteState = null;
	let escaped = false;
	for (let i = 0; i < value.length; i += 1) {
		const ch = value[i];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (quote === "'") {
			if (ch === "'") quote = null;
			continue;
		}
		if (quote === 'ansi-c') {
			if (ch === '\\') {
				escaped = true;
			} else if (ch === "'") {
				quote = null;
			}
			continue;
		}
		if (quote === '"' || quote === '`') {
			if (ch === '\\') {
				escaped = true;
			} else if (ch === quote) {
				quote = null;
			}
			continue;
		}
		if (ch === '\\') {
			escaped = true;
			continue;
		}
		if (ch === '$' && value[i + 1] === "'") {
			quote = 'ansi-c';
			i += 1;
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			quote = ch;
			continue;
		}
		if ('()[]{}'.includes(ch)) return true;
	}
	return false;
}

function hasDangerousSensitiveAssignmentValueSyntax(value: string): boolean {
	if (/\\[ \t]*$/.test(value)) return true;
	const unescaped = stripShellEscapes(value);
	if (/\$['"]/.test(unescaped)) return true;
	if (/\$[\(\{\[]/.test(unescaped)) return true;
	if (/<\(|>\(/.test(unescaped)) return true;
	return /\$(?:[A-Za-z_@*#?0-9!$&-])/.test(unescaped);
}

function getStandaloneKnownEnvExemptions(
	line: string,
	startIndex: number,
	prefix: ShellAssignmentPrefix
): DangerousAssignmentValueOptions | null {
	const leading = line.slice(0, startIndex).trim();
	if (leading !== '' && leading !== '-' && leading !== '*') return null;
	if (prefix.key === 'LESSOPEN') return { allowLeadingPipe: true };
	if (prefix.key === 'LS_COLORS') return { allowAnsiSemicolon: true };
	return null;
}

function isSafeStandaloneKnownEnvLine(line: string): boolean {
	const marker = /^[ \t]*(?:[-*][ \t]+)?/.exec(line);
	const start = marker ? marker[0].length : 0;
	const prefix = readShellAssignmentPrefixAt(line, start);
	if (!prefix) return false;
	const options = getStandaloneKnownEnvExemptions(line, start, prefix);
	if (!options) return false;
	return !hasDangerousAssignmentValueSyntax(line.slice(prefix.valueStart), options);
}

function isYamlBlockScalarHeaderLine(line: string): boolean {
	return /^[ \t]*(?:[-*][ \t]+)?(?:(?:&[^ \t#]+|![^ \t#]+)[ \t]+)*(?:"(?:[^"\\\n]|\\.)*"|'(?:''|\\.|[^'\n])*'|[A-Za-z_][A-Za-z0-9_.-]*)[ \t]*:[ \t]*(?:(?:&[^ \t#]+|![^ \t#]+)[ \t]+)*[|>][0-9+-]*[ \t]*(?:#.*)?$/.test(
		line
	);
}

/**
 * Scan every assignment token on a line, regardless of preceding commands,
 * redirections, or separators. Dangerous shell value syntax fails closed for
 * the whole field; ordinary single-line diagnostics and explicitly scoped
 * standalone known-env entries remain eligible for normal redaction.
 */
function skipShellQuotedRegion(line: string, startIndex: number): number {
	let quote = line[startIndex];
	let index = startIndex + 1;
	if (quote === '$' && (line[startIndex + 1] === '"' || line[startIndex + 1] === "'")) {
		quote = line[startIndex + 1];
		index = startIndex + 2;
	}
	if (quote !== '"' && quote !== "'" && quote !== '`') return startIndex + 1;
	const ansiC = quote === "'" && line[startIndex] === '$';
	let escaped = false;
	for (let i = index; i < line.length; i += 1) {
		const ch = line[i];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === '\\' && (quote !== "'" || ansiC)) {
			escaped = true;
			continue;
		}
		if (ch === quote) {
			if (quote === "'" && !ansiC && line[i + 1] === "'") {
				i += 1;
				continue;
			}
			return i + 1;
		}
	}
	return line.length;
}

function hasDangerousShellAssignmentSyntaxAnywhere(line: string): boolean {
	for (let index = 0; index < line.length; ) {
		const ch = line[index];
		if (
			ch === '"' ||
			ch === "'" ||
			ch === '`' ||
			(ch === '$' && (line[index + 1] === '"' || line[index + 1] === "'"))
		) {
			index = skipShellQuotedRegion(line, index);
			continue;
		}
		if (!/[A-Za-z_]/.test(ch)) {
			index += 1;
			continue;
		}
		if (index > 0 && !/[\s;|&(){}!<>]/.test(line[index - 1])) {
			index += 1;
			continue;
		}
		const prefix = readShellAssignmentPrefixAt(line, index);
		if (!prefix) {
			index += 1;
			continue;
		}
		const value = line.slice(prefix.valueStart);
		if (isSensitiveDiagnosticKey(prefix.key)) {
			if (hasDangerousSensitiveAssignmentValueSyntax(value)) return true;
			index = prefix.valueStart;
			continue;
		}
		if (prefix.hasSubscript) return true;
		const options: DangerousAssignmentValueOptions =
			getStandaloneKnownEnvExemptions(line, index, prefix) ?? {};
		if (isDiagnosticFieldKey(prefix.key)) {
			options.allowDiagnosticCurrency = true;
		}
		if (hasDangerousAssignmentValueSyntax(value, options)) return true;
		index += 1;
	}
	return false;
}

function lineHasExecutableShellSyntax(line: string): boolean {
	if (isYamlBlockScalarHeaderLine(line)) return false;
	const scan = scanShellSyntax(line);
	if (scan.forbiddenSyntax) return true;
	for (let index = 0; index < scan.operators.length; index += 1) {
		const operator = scan.operators[index];
		if (operator.op === '&&' || operator.op === '||' || operator.op === '|') return true;
		const nextStart =
			index + 1 < scan.operators.length ? scan.operators[index + 1].start : line.length;
		const segment = line.slice(operator.end, nextStart);
		if (!isSafeShellContinuationSegment(segment)) return true;
	}
	return false;
}

function hasRawShellSyntax(line: string): boolean {
	if (/\\\s*$/.test(line)) return true;
	if (hasUnclosedShellQuote(line)) return true;
	const unescaped = stripShellEscapes(line);
	if (/BASH_FUNC_/i.test(unescaped)) return true;
	if (/\$[\(\{\[]|`|<\(|>\(|\[\[|\]\]|<<</.test(unescaped)) return true;
	if (/<<-?(?:[ \t]*(?:''|""|'[^']*'|"[^"]*"|[A-Za-z_][A-Za-z0-9_]*))/.test(unescaped)) {
		return true;
	}
	if (/[()[\]{}]/.test(unescaped)) return true;
	if (/\|\||&&/.test(unescaped)) return true;
	if (/;(?!\d)|;\s*$/.test(unescaped)) return true;
	if (
		/\b(?:case|esac|if|then|else|elif|fi|for|while|until|do|done|select|function|time|coproc)\b/.test(
			unescaped
		)
	) {
		return true;
	}
	if (/\$(?:[A-Za-z_@*#?0-9-]|\()/.test(unescaped)) return true;
	return false;
}

const shellFunctionNamePattern = '[^\\s;|&()<>{}]+';
const shellFunctionPrefixPattern =
	'(?:(?:(?:if|then|elif|else|while|until|for|select|case|in|do|done|esac|fi|time|coproc|!|command|builtin|exec|nohup|local|declare|typeset|readonly|export|env|sudo|doas|nice)\\s+|(?:--?[A-Za-z0-9-]+|--)\\s+))*';
const shellFunctionContextPattern = `(?:^|[\\n;|&({)}])\\s*${shellFunctionPrefixPattern}`;
const shellFunctionSignatureGapPattern = String.raw`(?:[ \t]|\\\r?\n)*`;
const shellFunctionBodyGapPattern = String.raw`(?:[ \t]|\\\r?\n|\r?\n|#[^\n]*(?:\n|$))*`;
const shellFunctionBodyStartPattern =
	'(?:\{|\\(|\\[\\[?|!|(?:if|then|elif|else|while|until|for|select|case|in|do|done|time|function|coproc)(?=\\s|$))';
const shellFunctionKeywordDefinitionPattern = new RegExp(
	`${shellFunctionContextPattern}function\\s+${shellFunctionNamePattern}${shellFunctionSignatureGapPattern}(?:\\([ \\t]*\\))?[ \\t]*${shellFunctionBodyGapPattern}${shellFunctionBodyStartPattern}`
);
const shellFunctionParenDefinitionPattern = new RegExp(
	`${shellFunctionContextPattern}${shellFunctionNamePattern}${shellFunctionSignatureGapPattern}\\([ \\t]*\\)[ \\t]*${shellFunctionBodyGapPattern}${shellFunctionBodyStartPattern}`
);

function hasShellFunctionDefinition(text: string): boolean {
	return (
		shellFunctionKeywordDefinitionPattern.test(text) ||
		shellFunctionParenDefinitionPattern.test(text)
	);
}

function hasShellHeredocSyntax(text: string): boolean {
	// Any heredoc redirection (`<<` / `<<-`) is shell grammar, regardless of
	// delimiter spelling, including ANSI-C and locale-quoted delimiters.
	// Here-strings (`<<<`) are handled as shell redirection syntax separately.
	return /(?<!<)<<(?!<)-?[ \t]*[^\s]/.test(text);
}

function hasExplicitShellEnvPrefix(line: string): boolean {
	const trimmed = line.trimStart();
	if (/^(?:[-*]\s+)?(?:export|declare|typeset|readonly)\b/.test(trimmed)) return true;
	return /^(?:[-*]\s+)?env[ \t]+/.test(trimmed);
}

function resolveSensitiveValueStart(text: string, valueStart: number): number {
	let pos = valueStart;
	while (pos < text.length && /[ \t\r\n]/.test(text[pos])) pos += 1;
	return pos;
}

function sensitiveCredentialValueSpansLines(
	text: string,
	rawValueStart: number,
	allowStructuredWrapper = true
): boolean {
	const valueStart = resolveSensitiveValueStart(text, rawValueStart);
	if (valueStart >= text.length) return false;
	const lineEnd = text.indexOf('\n', valueStart);
	const firstLineEnd = lineEnd === -1 ? text.length : lineEnd;
	const firstLineValue = text.slice(valueStart, firstLineEnd);
	if (/\\[ \t]*$/.test(firstLineValue)) return true;
	if (hasDangerousSensitiveAssignmentValueSyntax(firstLineValue)) return true;
	const first = text[valueStart];
	if (first === '"' || first === "'" || first === '`') {
		if (findEmbeddedQuoteEnd(text, valueStart, first) === -1) return true;
	}
	if (
		first === '(' ||
		((first === '[' || first === '{') && allowStructuredWrapper)
	) {
		const closeChar = first === '(' ? ')' : first === '[' ? ']' : '}';
		const closeIndex = findMatchingWrapperClose(text, valueStart, first, closeChar);
		if (closeIndex === -1) return true;
		return text.slice(valueStart, closeIndex).includes('\n');
	}
	if (lineEnd === -1) return false;
	for (let i = valueStart; i < firstLineEnd; i += 1) {
		const ch = text[i];
		if (ch !== '"' && ch !== "'" && ch !== '`') continue;
		if (findEmbeddedQuoteEnd(text, i, ch) === -1) return true;
		i = findEmbeddedQuoteEnd(text, i, ch);
	}
	return false;
}

function lineHasSensitiveKeyAssignment(line: string): boolean {
	let index = 0;
	while (index < line.length) {
		const ch = line[index];
		if (
			ch === '"' ||
			ch === "'" ||
			ch === '`' ||
			(ch === '$' && (line[index + 1] === '"' || line[index + 1] === "'"))
		) {
			const assignment = matchKeyAssignmentAt(line, index);
			if (assignment && isSensitiveDiagnosticKey(assignment.key)) return true;
			const next = skipShellQuotedRegion(line, index);
			index = next > index ? next : index + 1;
			continue;
		}
		const assignment = matchKeyAssignmentAt(line, index);
		if (assignment && isSensitiveDiagnosticKey(assignment.key)) return true;
		index += 1;
	}
	return false;
}

function hasBlankLineIndentedSensitiveContinuation(lines: string[]): boolean {
	for (let index = 0; index < lines.length - 1; index += 1) {
		const line = lines[index];
		if (!line.trim() || !lineHasSensitiveKeyAssignment(line)) continue;
		let nextIndex = index + 1;
		let sawBlank = false;
		while (nextIndex < lines.length && lines[nextIndex].trim() === '') {
			sawBlank = true;
			nextIndex += 1;
		}
		if (!sawBlank || nextIndex >= lines.length) continue;
		const continuation = lines[nextIndex];
		if (/^[ \t]/.test(continuation) && continuation.trim().length > 0) return true;
	}
	return false;
}

function hasUnsafeMultilineSensitiveCredential(text: string): boolean {
	if (hasBlankLineIndentedSensitiveContinuation(text.split('\n'))) return true;
	for (let index = 0; index < text.length; index += 1) {
		const cli = matchCliFlagAt(text, index);
		if (cli && sensitiveCredentialValueSpansLines(text, cli.valueStart)) return true;
		const assignment = matchKeyAssignmentAt(text, index);
		if (
			assignment &&
			isSensitiveDiagnosticKey(assignment.key) &&
			sensitiveCredentialValueSpansLines(
				text,
				assignment.valueStart,
				assignment.separator === '='
			)
		) {
			return true;
		}
	}
	return false;
}

function isRawShellEnvironmentDump(text: string): boolean {
	if (/BASH_FUNC_/i.test(text)) return true;
	if (text.includes('<<<')) return true;
	if (text.split('\n').some((line) => /\\[ \t]*$/.test(line))) return true;
	if (hasShellFunctionDefinition(text)) return true;
	if (hasShellHeredocSyntax(text)) return true;
	if (hasUnsafeMultilineSensitiveCredential(text)) return true;
	if (isValidJsonObjectText(text)) {
		return validJsonObjectHasShellSyntax(text);
	}
	const lines = text.split('\n');
	const validJsonObjectLines = findValidJsonObjectLineIndices(lines);
	let sensitiveHeaderContinuation = false;
	for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
		const line = lines[lineIndex];
		if (!line.trim()) {
			sensitiveHeaderContinuation = false;
			continue;
		}
		const indented = /^[ \t]/.test(line);
		const inSensitiveHeaderContinuation = indented && sensitiveHeaderContinuation;
		if (!indented) {
			const headerMatch = /^[ \t]*([A-Za-z_][A-Za-z0-9_-]*)[ \t]*:/.exec(line);
			sensitiveHeaderContinuation =
				!!headerMatch && isCredentialHeaderKey(headerMatch[1]);
		}
		const maskedLine = maskSensitiveCredentialValuesInLine(line);
		const allowJsonObject = validJsonObjectLines.has(lineIndex);
		const standaloneLine =
			allowJsonObject || line.trimStart().startsWith('{') ? line : maskedLine;
		if (hasDangerousShellAssignmentSyntaxAnywhere(maskedLine)) return true;
		if (
			!isYamlBlockScalarHeaderLine(line) &&
			!isSafeStandaloneKnownEnvLine(line) &&
			lineHasExecutableShellSyntax(maskedLine)
		) {
			return true;
		}
		if (
			!isYamlBlockScalarHeaderLine(line) &&
			!isSafeStandaloneKnownEnvLine(line) &&
			(lineHasAssignmentCommandTail(maskedLine) ||
				(!inSensitiveHeaderContinuation &&
					lineHasStandaloneShellCommand(standaloneLine, allowJsonObject)))
		) {
			return true;
		}
		if (hasExplicitShellEnvPrefix(line)) {
			if (hasRawShellSyntax(line)) return true;
			continue;
		}
		if (!isShellEnvAssignmentLine(line)) continue;
		if (hasRawShellSyntax(line)) return true;
	}
	return false;
}
const redactedEnvironmentDump = '[redacted environment dump]';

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

function maskSpan(line: string, start: number, end: number): string {
	const clampedStart = Math.max(0, Math.min(start, line.length));
	const clampedEnd = Math.max(clampedStart, Math.min(end, line.length));
	return 'x'.repeat(clampedEnd - clampedStart);
}

/**
 * Replace sensitive credential values that will be redacted with inert
 * placeholders before scanning for executable shell syntax. This keeps
 * credential-header punctuation/values from looking like shell commands while
 * leaving tail assignments, siblings, and commands visible to the detector.
 */
function maskSensitiveCredentialValuesInLine(line: string): string {
	let result = '';
	let lastEmit = 0;
	let i = 0;
	while (i < line.length) {
		const cli = matchCliFlagAt(line, i);
		if (cli) {
			const redaction = redactSensitiveValue(line, cli.valueStart, {
				spaced: cli.spaced,
				allowSiblingFlag: cli.spaced,
				allowSiblingAssignment: cli.spaced,
				consumeCliSeparators: true
			});
			if (redaction) {
				result +=
					line.slice(lastEmit, cli.valueStart) +
					maskSpan(line, cli.valueStart, redaction.end);
				lastEmit = redaction.end;
				i = redaction.end;
				continue;
			}
		}
		const assignment = matchKeyAssignmentAt(line, i);
		if (assignment && isSensitiveDiagnosticKey(assignment.key)) {
			const firstValueChar = line[assignment.valueStart];
			const headerAbsentStart =
				(firstValueChar === '#' && assignment.spaced) ||
				(assignment.spaced && looksLikeCliFlagAt(line, assignment.valueStart)) ||
				(assignment.separator === '=' &&
					assignment.spaced &&
					looksLikeSiblingAssignmentAt(line, assignment.valueStart));
			if (
				isCredentialHeaderKey(assignment.key) &&
				!headerAbsentStart &&
				firstValueChar !== undefined &&
				firstValueChar !== '{' &&
				firstValueChar !== '['
			) {
				const headerRedaction = redactCredentialHeaderValue(
					line,
					assignment.valueStart,
					assignment.key
				);
				if (headerRedaction) {
					result +=
						line.slice(lastEmit, assignment.valueStart) +
						maskSpan(line, assignment.valueStart, headerRedaction.end);
					lastEmit = headerRedaction.end;
					i = headerRedaction.end;
					continue;
				}
			}
			const spacedEquals = assignment.separator === '=' && assignment.spaced;
			const redaction = redactSensitiveValue(line, assignment.valueStart, {
				spaced: assignment.spaced,
				allowSiblingFlag: spacedEquals,
				allowSiblingAssignment: spacedEquals
			});
			if (redaction) {
				result +=
					line.slice(lastEmit, assignment.valueStart) +
					maskSpan(line, assignment.valueStart, redaction.end);
				lastEmit = redaction.end;
				i = redaction.end;
				continue;
			}
		}
		i += 1;
	}
	return result + line.slice(lastEmit);
}

/**
 * Redact sensitive key/value assignments and CLI flags at any nesting depth
 * in JSON/object/list payloads and free-form diagnostics. Scanning advances
 * character by character so keys after separators, prefixes, newlines, and
 * quoted string text are never skipped, while replacements never re-enter
 * already-redacted values.
 */
function redactAssignments(text: string): string {
	if (hasUnsafeMultilineSensitiveCredential(text)) return redactedEnvironmentDump;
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
 * diagnostic. Ordinary non-sensitive message text is preserved, while raw
 * shell environment/function dumps fail closed as a whole field because their
 * grammar cannot be safely reduced without risking disclosure.
 */
export function sanitizeDiagnosticText(value: unknown): string | null {
	if (typeof value !== 'string') return null;
	// Preserve leading indentation during line-based YAML/env processing; the
	// final result is trimmed at the end like before.
	let text = value.replace(/\u0000/g, '').replace(/\r\n/g, '\n');
	if (!text.trim()) return null;

	// Raw shell environment/function dumps are redacted as a whole field: shell
	// grammar is too permissive to safely reduce every continuation form.
	if (isRawShellEnvironmentDump(text)) return redactedEnvironmentDump;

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
		const isShellEnvDumpLine = isShellEnvAssignmentLine(line);
		const isEnvDumpLine =
			isShellEnvDumpLine || isColonEnvAssignment(line, lines[lineIndex + 1] ?? '');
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
