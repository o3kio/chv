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
	'mode',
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
	if (!cleaned) return false;
	const words = readDecodedShellWords(cleaned);
	const resolved = resolveEffectiveCommandWords(words);
	if (!resolved || resolved.command !== 'env') return false;
	const tokens = resolved.words.slice(resolved.commandIndex + 1);
	const analysis = analyzeEnvTokens(tokens);
	return analysis.hasAssignment && !analysis.hasCommand && !analysis.malformed;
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

// Diagnostic status words that may follow an environment builtin in ordinary
// prose (for example `set failed`). This is intentionally a small closed set:
// non-assignment builtin invocations otherwise fail closed as environment
// dumps.
const environmentBuiltinProseWords = new Set([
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
	'occurred',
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
	'warning',
	'warn',
	'fatal',
	'critical',
	'empty',
	'full',
	'low',
	'high',
	'expired',
	'waiting',
	'loading',
	'starting',
	'stopping',
	'stopped',
	'started',
	'offline',
	'online',
	'healthy',
	'unhealthy',
	'degraded',
	'busy',
	'idle',
	'locked',
	'unlocked',
	'open',
	'closed'
]);

function isEnvironmentBuiltinDiagnosticProse(words: DecodedShellWord[]): boolean {
	if (words.length <= 1) return false;
	for (let index = 1; index < words.length; index += 1) {
		const normalized = words[index].decoded.replace(/[.,;:!?]+$/, '').toLowerCase();
		if (!environmentBuiltinProseWords.has(normalized)) return false;
	}
	return true;
}

function classifyShellEnvironmentBuiltinLine(
	line: string
): ShellEnvironmentBuiltinKind {
	const cleaned = stripListMarker(stripInlineComment(line)).trim();
	if (!cleaned) return 'none';
	const words = readDecodedShellWords(cleaned);
	const resolved = resolveEffectiveCommandWords(words);
	if (!resolved) return 'none';
	const commandLower = resolved.command.toLowerCase();
	if (!shellEnvironmentBuiltinWords.has(commandLower)) return 'none';
	const effectiveWords = resolved.words.slice(resolved.commandIndex);
	if (effectiveWords[0].unclosedQuote) return 'dump';
	let index = 1;
	while (index < effectiveWords.length) {
		const value = effectiveWords[index].decoded;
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
	for (; index < effectiveWords.length; index += 1) {
		const value = effectiveWords[index].decoded;
		if (
			/^[A-Za-z_][A-Za-z0-9_]*=/.test(value) ||
			isBashFunctionEnvAssignment(value)
		) {
			return 'assignment';
		}
	}
	if (isEnvironmentBuiltinDiagnosticProse(effectiveWords)) return 'prose';
	// Bare, option-only, and non-assignment environment builtins can dump the
	// shell environment or declare names/values; fail closed rather than
	// preserving them.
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
function isLiteralBracePlaceholderAt(text: string, index: number): boolean {
	return text[index] === '{' && text[index + 1] === '}';
}

function readDecodedShellWord(text: string, start: number): DecodedShellWord | null {
	if (start >= text.length) return null;
	if (/\s/.test(text[start])) return null;
	if (
		';|&<>(){}'.includes(text[start]) &&
		!(text[start] === '{' && isLiteralBracePlaceholderAt(text, start))
	) {
		return null;
	}
	let i = start;
	let decoded = '';
	let unclosedQuote = false;
	let hadQuote = false;
	let hadEscape = false;
	let hadSubstitution = false;
	while (i < text.length) {
		const ch = text[i];
		if (/\s/.test(ch)) break;
		if (';|&<>(){}'.includes(ch)) {
			if (ch === '{' && isLiteralBracePlaceholderAt(text, i)) {
				decoded += '{}';
				i += 2;
				continue;
			}
			break;
		}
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

interface EnvTokenAnalysis {
	hasAssignment: boolean;
	hasCommand: boolean;
	malformed: boolean;
	hasSplitString: boolean;
	commandToken: string | null;
	commandTokenIndex: number | null;
}

function analyzeEnvTokens(tokens: DecodedShellWord[], depth = 0): EnvTokenAnalysis {
	let index = 0;
	let hasAssignment = false;
	let hasCommand = false;
	let malformed = false;
	let hasSplitString = false;
	let commandToken: string | null = null;
	let commandTokenIndex: number | null = null;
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
		if (!commandToken && inner.commandToken) {
			commandToken = inner.commandToken;
			commandTokenIndex = inner.commandTokenIndex;
		}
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
				if (spec.splitString) hasSplitString = true;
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
					if (flag === 'S') {
						hasSplitString = true;
						mergeSplitString(optionValue);
					}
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
		commandToken = value;
		commandTokenIndex = index;
		break;
	}
	return {
		hasAssignment,
		hasCommand,
		malformed,
		hasSplitString,
		commandToken,
		commandTokenIndex
	};
}

interface ResolvedShellCommand {
	command: string;
	commandIndex: number;
	words: DecodedShellWord[];
}

const simpleCommandWrappers = new Set([
	'command',
	'builtin',
	'exec',
	'sudo',
	'timeout',
	'nice',
	'nohup',
	'doas',
	'busybox',
	'time',
	'ionice',
	'stdbuf',
	'setsid',
	'taskset',
	'chroot',
	'flock',
	'chrt',
	'unbuffer',
	'watch',
	'su',
	'strace',
	'ltrace',
	'unshare',
	'nsenter',
	'systemd-run',
	'xargs'
]);
const wrapperShortOptionsWithArg: Record<string, Set<string>> = {
	command: new Set(),
	builtin: new Set(),
	exec: new Set(['a']),
	sudo: new Set(['u', 'g', 'p', 'h', 'r', 't', 'U', 'D', 'R', 'T', 'C', 'c']),
	timeout: new Set(['k', 's']),
	nice: new Set(['n']),
	nohup: new Set(),
	doas: new Set(['a', 'C', 'u']),
	busybox: new Set(),
	time: new Set(['f', 'o']),
	ionice: new Set(['c', 'n', 'p', 'P', 'u']),
	stdbuf: new Set(['i', 'o', 'e']),
	setsid: new Set(),
	taskset: new Set(['c']),
	chroot: new Set(),
	flock: new Set(['w', 'E', 'c']),
	chrt: new Set(['T', 'P', 'D']),
	unbuffer: new Set(),
	watch: new Set(['n', 'q']),
	su: new Set(['c', 's', 'g', 'G', 'w']),
	strace: new Set([
		'e',
		'o',
		'p',
		's',
		'S',
		'u',
		'E',
		'a',
		'b',
		'I',
		'P',
		'U',
		'X',
		'O'
	]),
	ltrace: new Set(['e', 'o', 'p', 's', 'u', 'a', 'A', 'd', 'D', 'x', 'w', 'F', 'l', 'n']),
	unshare: new Set(['S', 'G', 'R', 'w']),
	nsenter: new Set(['t', 'S', 'G', 'W']),
	'systemd-run': new Set(['u', 'p', 'E', 'M', 'H']),
	xargs: new Set(['I', 'L', 'n', 'P', 's', 'd', 'E', 'a'])
};
const wrapperLongOptionsWithArg: Record<string, Set<string>> = {
	command: new Set(),
	builtin: new Set(),
	exec: new Set(),
	sudo: new Set([
		'user',
		'group',
		'prompt',
		'host',
		'role',
		'type',
		'other-user',
		'chdir',
		'chroot',
		'command-timeout',
		'close-from',
		'login-class'
	]),
	timeout: new Set(['kill-after', 'signal']),
	nice: new Set(['adjustment']),
	nohup: new Set(),
	doas: new Set(['action', 'config', 'user']),
	busybox: new Set(),
	time: new Set(['format', 'output']),
	ionice: new Set(['class', 'classdata', 'pid', 'pgid', 'uid']),
	stdbuf: new Set(['input', 'output', 'error']),
	setsid: new Set(),
	taskset: new Set(['cpu-list']),
	chroot: new Set(['userspec', 'groups']),
	flock: new Set(['timeout', 'wait', 'conflict-exit-code', 'command']),
	chrt: new Set(['sched-runtime', 'sched-period', 'sched-deadline', 'policy']),
	unbuffer: new Set(),
	watch: new Set(['interval', 'equexit']),
	su: new Set([
		'command',
		'shell',
		'group',
		'supp-group',
		'whitelist-environment',
		'session-command'
	]),
	strace: new Set([
		'trace',
		'abbrev',
		'verbose',
		'raw',
		'fault',
		'inject',
		'output',
		'attach',
		'pid',
		'string',
		'string-limit',
		'size',
		'user',
		'env',
		'argv0',
		'align',
		'columns',
		'read',
		'write',
		'desc',
		'signal',
		'status',
		'kvm',
		'const-print-style',
		'interruptible',
		'detach-on',
		'trace-path',
		'trace-fds',
		'decode-pids',
		'stack-trace-frame-limit',
		'summary-sort-by',
		'summary-syscall-overhead',
		'summary-columns',
		'syscall-limit'
	]),
	ltrace: new Set([
		'eval',
		'output',
		'pid',
		'string',
		'max-string',
		'user',
		'align',
		'config',
		'debug',
		'debug-file',
		'indent',
		'library',
		'max-depth',
		'where',
		'environment'
	]),
	unshare: new Set([
		'wd',
		'root',
		'setuid',
		'setgid',
		'setgroups',
		'map-user',
		'map-group',
		'map-users',
		'map-groups',
		'propagation',
		'monotonic',
		'boottime'
	]),
	nsenter: new Set(['target', 'wdns', 'wd', 'root', 'setuid', 'setgid']),
	'systemd-run': new Set([
		'unit',
		'property',
		'setenv',
		'machine',
		'host',
		'slice',
		'description',
		'working-directory',
		'uid',
		'gid',
		'nice',
		'on-active',
		'on-boot',
		'on-startup',
		'on-unit-active',
		'on-unit-inactive',
		'on-calendar',
		'timer-property',
		'service-type',
		'kill-mode',
		'restart',
		'runtime-directory',
		'expand-environment',
		'path-property',
		'socket-property',
		'triggered-by',
		'environment'
	]),
	xargs: new Set([
		'max-args',
		'max-procs',
		'max-chars',
		'delimiter',
		'arg-file',
		'process-slot-var'
	])
};

// Long options whose argument is optional. For xargs `--replace`/`--eof`,
// an unattached optional argument is omitted unless the next token is the
// literal `{}` placeholder (`--replace {} env`); for `--replace env` and
// `--eof env`, `env` remains the wrapped command.
const wrapperLongOptionalArgs: Record<string, Set<string>> = {
	xargs: new Set(['replace', 'eof', 'max-lines'])
};

// Short options with optional arguments (`xargs -i`, `-e`, `-l`). An
// unattached placeholder `{}` is consumed for `-i {} env`; otherwise the
// next non-option token remains the wrapped command.
const wrapperShortOptionalArgs: Record<string, Set<string>> = {
	xargs: new Set(['i', 'e', 'l'])
};

function shellCommandBasename(decoded: string): string {
	const slash = decoded.lastIndexOf('/');
	return slash === -1 ? decoded : decoded.slice(slash + 1);
}

const executableEnvPathPrefixes = [
	'./',
	'../',
	'bin/',
	'sbin/',
	'/bin/',
	'/sbin/',
	'/usr/bin/',
	'/usr/sbin/',
	'/usr/local/bin/',
	'/usr/local/sbin/'
];

function resolvedCommandName(decoded: string): string {
	if (!decoded.includes('/')) return decoded;
	// Resolve basenames only under executable-style prefixes. Arbitrary
	// absolute paths to builtins/wrappers and relative slash prose
	// (`data/export`, `/var/log/export`, `/tmp/env`, `/opt/bin/printenv`)
	// remain ordinary text.
	for (const prefix of executableEnvPathPrefixes) {
		if (!decoded.startsWith(prefix)) continue;
		const base = shellCommandBasename(decoded);
		if (base === 'env' || base === 'printenv' || simpleCommandWrappers.has(base)) {
			return base;
		}
		return decoded;
	}
	return decoded;
}

function isLeadingShellAssignmentWord(word: DecodedShellWord): boolean {
	if (word.unclosedQuote) return false;
	// Keep an empty assignment command tail such as `status= env` as
	// command-like prose while still resolving real leading assignment
	// prefixes such as `FOO=bar env`.
	return /^[A-Za-z_][A-Za-z0-9_]*(?:\[[^\]]*\])?\+?=./s.test(word.raw);
}

// Wrappers whose option list is followed by a positional operand (duration,
// mask, root, lock path, priority, login user) before the wrapped command.
// Unknown long options must not consume that positional token there or the
// resolver can skip past the actual command and fail open.
const positionalOperandWrappers = new Set([
	'timeout',
	'taskset',
	'chroot',
	'flock',
	'chrt',
	'su'
]);

function wordStartsEnvOrWrapperCommand(word: DecodedShellWord): boolean {
	if (word.unclosedQuote) return true;
	const value = word.decoded;
	if (value.startsWith('-')) return true;
	const resolved = resolvedCommandName(value);
	return resolved === 'env' || resolved === 'printenv' || simpleCommandWrappers.has(resolved);
}

function shouldConsumeUnknownLongOptionArg(
	words: DecodedShellWord[],
	nextIndex: number,
	wrapper: string
): boolean {
	if (positionalOperandWrappers.has(wrapper)) return false;
	if (nextIndex >= words.length) return false;
	const next = words[nextIndex];
	if (next.unclosedQuote) return false;
	const value = next.decoded;
	if (value.length === 0 || value.startsWith('-') || value === '{}') return false;
	// If the next token is itself an env/printenv/wrapper command, treat the
	// unknown option as flag-shaped and leave the command for resolution.
	if (wordStartsEnvOrWrapperCommand(next)) return false;
	return true;
}

function skipWrapperOptionTokens(
	words: DecodedShellWord[],
	startIndex: number,
	wrapper: string
): number {
	const shortWithArg = wrapperShortOptionsWithArg[wrapper] ?? new Set<string>();
	const longWithArg = wrapperLongOptionsWithArg[wrapper] ?? new Set<string>();
	const longOptional = wrapperLongOptionalArgs[wrapper] ?? new Set<string>();
	const shortOptional = wrapperShortOptionalArgs[wrapper] ?? new Set<string>();
	let index = startIndex;
	while (index < words.length) {
		const word = words[index];
		if (word.unclosedQuote) break;
		const value = word.decoded;
		if (value === '--') return index + 1;
		if (value.startsWith('--') && value.length > 2) {
			const equalsIndex = value.indexOf('=');
			const name = equalsIndex === -1 ? value.slice(2) : value.slice(2, equalsIndex);
			index += 1;
			if (equalsIndex === -1 && longOptional.has(name)) {
				if (index < words.length && words[index].decoded === '{}') index += 1;
			} else if (equalsIndex === -1 && longWithArg.has(name) && index < words.length) {
				index += 1;
			} else if (
				equalsIndex === -1 &&
				!longWithArg.has(name) &&
				!longOptional.has(name) &&
				shouldConsumeUnknownLongOptionArg(words, index, wrapper)
			) {
				// Conservative fallback for an unrecognized split-argument long
				// option (`--some-future-option VALUE env`) on wrappers without a
				// positional operand before the command.
				index += 1;
			}
			continue;
		}
		if (value.startsWith('-') && value.length > 1) {
			const flags = value.slice(1);
			let consumesNext = false;
			let mayConsumePlaceholder = false;
			for (let flagIndex = 0; flagIndex < flags.length; flagIndex += 1) {
				const flag = flags[flagIndex];
				if (shortWithArg.has(flag)) {
					if (flagIndex === flags.length - 1) consumesNext = true;
					break;
				}
				if (shortOptional.has(flag)) {
					if (flagIndex === flags.length - 1) mayConsumePlaceholder = true;
					break;
				}
			}
			if (consumesNext) {
				index += 2;
			} else if (
				mayConsumePlaceholder &&
				index + 1 < words.length &&
				words[index + 1].decoded === '{}'
			) {
				index += 2;
			} else {
				index += 1;
			}
			continue;
		}
		break;
	}
	return Math.min(index, words.length);
}

function wrapperRequestsCommandQuery(
	words: DecodedShellWord[],
	startIndex: number
): boolean {
	for (let index = startIndex; index < words.length; index += 1) {
		const value = words[index].decoded;
		if (value === '--') return false;
		if (value.startsWith('--') && value.length > 2) continue;
		if (value.startsWith('-') && value.length > 1) {
			const flags = value.slice(1);
			if (flags.includes('v') || flags.includes('V')) return true;
			continue;
		}
		return false;
	}
	return false;
}

function extractWrapperCommandString(
	words: DecodedShellWord[],
	startIndex: number,
	wrapper: string
): string | null {
	if (wrapper !== 'su' && wrapper !== 'flock') return null;
	const shortWithArg = wrapperShortOptionsWithArg[wrapper] ?? new Set<string>();
	const longWithArg = wrapperLongOptionsWithArg[wrapper] ?? new Set<string>();
	let index = startIndex;
	while (index < words.length) {
		const token = words[index];
		if (token.unclosedQuote) return null;
		const value = token.decoded;
		if (value === '--') return null;
		if (value.startsWith('--') && value.length > 2) {
			const equalsIndex = value.indexOf('=');
			const name = equalsIndex === -1 ? value.slice(2) : value.slice(2, equalsIndex);
			if (name === 'command' || name === 'session-command') {
				if (equalsIndex !== -1) return value.slice(equalsIndex + 1);
				const next = words[index + 1];
				return next && !next.unclosedQuote ? next.decoded : null;
			}
			index += equalsIndex === -1 && longWithArg.has(name) ? 2 : 1;
			continue;
		}
		if (value.startsWith('-') && value.length > 1 && value !== '-') {
			const flags = value.slice(1);
			let consumesNext = false;
			for (let flagIndex = 0; flagIndex < flags.length; flagIndex += 1) {
				const flag = flags[flagIndex];
				if (flag === 'c') {
					if (flagIndex < flags.length - 1) return flags.slice(flagIndex + 1);
					const next = words[index + 1];
					return next && !next.unclosedQuote ? next.decoded : null;
				}
				if (!shortWithArg.has(flag)) continue;
				if (flagIndex === flags.length - 1) consumesNext = true;
				break;
			}
			index += consumesNext ? 2 : 1;
			continue;
		}
		index += 1;
	}
	return null;
}

function skipWrapperInvocation(
	words: DecodedShellWord[],
	startIndex: number,
	wrapper: string
): number | null {
	if (wrapper === 'command') {
		if (wrapperRequestsCommandQuery(words, startIndex)) return null;
		return skipWrapperOptionTokens(words, startIndex, wrapper);
	}
	if (wrapper === 'timeout') {
		let index = skipWrapperOptionTokens(words, startIndex, wrapper);
		if (index >= words.length) return index;
		// `timeout [OPTIONS] DURATION COMMAND`: consume the duration operand
		// and allow options that appear after the duration.
		index += 1;
		index = skipWrapperOptionTokens(words, index, wrapper);
		return index;
	}
	if (wrapper === 'taskset') {
		let index = skipWrapperOptionTokens(words, startIndex, wrapper);
		if (index >= words.length) return index;
		let usedCpuList = false;
		for (let probe = startIndex; probe < index; probe += 1) {
			const value = words[probe].decoded;
			if (value.startsWith('--cpu-list')) {
				usedCpuList = true;
				break;
			}
			if (/^-[^-]/.test(value) && value.slice(1).includes('c')) {
				usedCpuList = true;
				break;
			}
		}
		// `taskset MASK COMMAND` carries a positional mask unless `-c`/
		// `--cpu-list` already supplied the CPU list as an option argument.
		if (!usedCpuList) index += 1;
		return Math.min(index, words.length);
	}
	if (wrapper === 'chroot' || wrapper === 'flock' || wrapper === 'chrt') {
		let index = skipWrapperOptionTokens(words, startIndex, wrapper);
		if (index < words.length) index += 1;
		return Math.min(index, words.length);
	}
	return skipWrapperOptionTokens(words, startIndex, wrapper);
}

function resolveEffectiveCommandWords(
	words: DecodedShellWord[],
	depth = 0
): ResolvedShellCommand | null {
	if (depth > 32) return null;
	let index = 0;
	while (index < words.length && isLeadingShellAssignmentWord(words[index])) index += 1;
	for (let wrapperDepth = 0; wrapperDepth < 32 && index < words.length; wrapperDepth += 1) {
		const token = words[index];
		if (token.unclosedQuote) return null;
		const command = resolvedCommandName(token.decoded);
		if (!simpleCommandWrappers.has(command)) {
			return { command, commandIndex: index, words };
		}
		if (command === 'su' || command === 'flock') {
			const commandString = extractWrapperCommandString(words, index + 1, command);
			if (commandString !== null) {
				const nestedWords = readDecodedShellWords(commandString);
				if (nestedWords.length === 0) return null;
				return resolveEffectiveCommandWords(nestedWords, depth + 1);
			}
		}
		const nextIndex = skipWrapperInvocation(words, index + 1, command);
		if (nextIndex === null) return null;
		index = nextIndex;
		while (index < words.length && isLeadingShellAssignmentWord(words[index])) index += 1;
	}
	if (index >= words.length) return null;
	const token = words[index];
	if (token.unclosedQuote) return null;
	const command = resolvedCommandName(token.decoded);
	if (simpleCommandWrappers.has(command)) return null;
	return { command, commandIndex: index, words };
}

function isEnvOrPrintenvCommandWords(words: DecodedShellWord[]): boolean {
	const resolved = resolveEffectiveCommandWords(words);
	if (!resolved) return false;
	if (resolved.command === 'env' || resolved.command === 'printenv') return true;
	const base = shellCommandBasename(resolved.command);
	return base === 'env' || base === 'printenv';
}

// `env` with no command prints the environment (or manipulates it without
// running anything), so bare/option-only forms remain raw environment dumps.
// Effective commands are resolved through absolute path prefixes and common
// wrappers (`command`, `builtin`, `exec`, `sudo`, `timeout`, `nice`, `nohup`,
// `doas`, `busybox`) plus leading assignments. Any `printenv` invocation fails
// closed, as does an `env` command whose operand resolves to another
// env/printenv invocation. Normal `env` command invocations such as
// `env -- echo ...` are preserved as diagnostic text; split-string forms stay
// fail-closed because they can carry nested environment assignment syntax.
function isRawEnvInvocationLine(line: string): boolean {
	const withoutMarker = line.replace(/^[ \t]*[-*][ \t]+/, '');
	let start = 0;
	while (start < withoutMarker.length && /[ \t]/.test(withoutMarker[start])) start += 1;
	if (start >= withoutMarker.length || withoutMarker[start] === '#') return false;
	const words = readDecodedShellWords(withoutMarker.slice(start));
	const resolved = resolveEffectiveCommandWords(words);
	if (!resolved) return false;
	if (resolved.command === 'printenv') return true;
	if (resolved.command !== 'env') return false;
	const tokens = resolved.words.slice(resolved.commandIndex + 1);
	const analysis = analyzeEnvTokens(tokens);
	if (analysis.hasCommand) {
		if (analysis.hasSplitString || analysis.malformed) return true;
		const commandIndex = analysis.commandTokenIndex;
		if (
			commandIndex !== null &&
			isEnvOrPrintenvCommandWords(tokens.slice(commandIndex))
		) {
			return true;
		}
		// Command tails that still carry assignment-shaped words are treated as
		// raw env/assignment dumps so hidden env values cannot leak.
		return tokens.some((token) => /(?:^|\s)[A-Za-z_][A-Za-z0-9_]*=/.test(token.decoded));
	}
	if (analysis.hasAssignment && !analysis.malformed) return false;
	return true;
}

function validJsonObjectHasShellSyntax(text: string): boolean {
	if (scanShellSyntax(text).forbiddenSyntax) return true;
	if (text.includes('`')) return true;
	if (/\$(?:[A-Za-z_@*#?!$-]|\$|[({[]|['"])/.test(text)) return true;
	if (/[<>]\(/.test(text)) return true;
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

function isValidJsonDocumentText(text: string): boolean {
	const trimmed = text.trim();
	if (!trimmed.startsWith('{') && !trimmed.startsWith('[')) return false;
	try {
		const parsed = JSON.parse(trimmed);
		return parsed !== null && typeof parsed === 'object';
	} catch {
		return false;
	}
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
	for (const line of lines) {
		if (!line.trim()) continue;
		const maskedLine = maskSensitiveCredentialValuesInLine(line);
		if (hasDangerousShellAssignmentSyntaxAnywhere(maskedLine)) return true;
		if (
			!isYamlBlockScalarHeaderLine(line) &&
			!isSafeStandaloneKnownEnvLine(line) &&
			lineHasExecutableShellSyntax(maskedLine)
		) {
			return true;
		}
		if (classifyShellEnvironmentBuiltinLine(line) === 'dump') return true;
		if (isRawEnvInvocationLine(line)) return true;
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
	'passphrase',
	'passphrases',
	'secret',
	'secrets',
	'token',
	'tokens',
	'credential',
	'credentials',
	'apikey',
	'apikeys',
	'connectionstring',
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
	['x', 'keys'],
	['database', 'url'],
	['connection', 'string'],
	['pass', 'phrase'],
	['pass', 'phrases']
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

const relaxedCredentialKeys = new Set(['pass', 'auth']);

function isRelaxedCredentialKey(key: string): boolean {
	return relaxedCredentialKeys.has(key.toLowerCase());
}

const safeRelaxedCredentialValues = new Set([
	'none',
	'oauth',
	'oauth2',
	'ldap',
	'saml',
	'oidc',
	'basic',
	'bearer',
	'digest',
	'mtls',
	'tls',
	'ssl',
	'required',
	'optional',
	'enabled',
	'disabled',
	'active',
	'inactive',
	'anonymous',
	'default',
	'auto',
	'manual',
	'public',
	'client',
	'server',
	'service',
	'external',
	'internal',
	'local',
	'remote'
]);

function isSafeRelaxedCredentialContent(content: string): boolean {
	const normalized = content.trim().toLowerCase().replace(/[.!?]+$/, '');
	if (!normalized) return false;
	if (normalized === 'null' || normalized === 'true' || normalized === 'false') return true;
	if (/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)%?$/.test(normalized)) return true;
	if (safeRelaxedCredentialValues.has(normalized)) return true;
	return environmentBuiltinProseWords.has(normalized);
}

interface RelaxedScalarInspection {
	end: number;
	safe: boolean;
	replacement: string;
}

function findParenthesizedAnnotationClose(text: string, openIndex: number): number {
	let depth = 0;
	for (let i = openIndex; i < text.length; i += 1) {
		const ch = text[i];
		if (ch === '\n' || ch === '\r') return -1;
		if (ch === '(') depth += 1;
		else if (ch === ')') {
			depth -= 1;
			if (depth === 0) return i;
		}
	}
	return -1;
}

function isSafeParenthesizedRelaxedAnnotation(content: string): boolean {
	const trimmed = content.trim();
	if (!trimmed) return false;
	const words = trimmed.split(/[\s,;/]+/).filter(Boolean);
	if (words.length === 0) return false;
	return words.every((word) => {
		const normalized = word.replace(/^[()[\]{}]+|[()[\]{}.,;:!?]+$/g, '');
		return normalized.length > 0 && isSafeRelaxedCredentialContent(normalized);
	});
}

function inspectRelaxedScalarAt(
	text: string,
	pos: number,
	limit: number
): RelaxedScalarInspection | null {
	if (pos >= limit) return null;
	const first = text[pos];
	if (first === '"' || first === "'") {
		const quoted = readQuotedStringAt(text, pos);
		if (!quoted) {
			return { end: Math.min(pos + 1, limit), safe: false, replacement: `${first}[redacted]` };
		}
		return {
			end: quoted.end,
			safe: isSafeRelaxedCredentialContent(quoted.content),
			replacement: `${first}[redacted]${first}`
		};
	}
	if (first === '`') {
		const close = findEmbeddedQuoteEnd(text, pos, '`');
		if (close === -1) {
			return { end: Math.min(pos + 1, limit), safe: false, replacement: '[redacted]' };
		}
		const content = text.slice(pos + 1, close);
		return {
			end: close + 1,
			safe: isSafeRelaxedCredentialContent(content),
			replacement: '[redacted]'
		};
	}
	if (
		first === '{' ||
		first === '[' ||
		first === '\n' ||
		first === '\r' ||
		first === ' ' ||
		first === '\t' ||
		first === ',' ||
		first === ';' ||
		first === ')' ||
		first === ']' ||
		first === '}'
	) {
		return null;
	}
	let end = pos;
	while (end < limit) {
		const ch = text[end];
		if (
			ch === '\n' ||
			ch === '\r' ||
			ch === ' ' ||
			ch === '\t' ||
			ch === ',' ||
			ch === ';' ||
			ch === ')' ||
			ch === ']' ||
			ch === '}'
		) {
			break;
		}
		end += 1;
	}
	if (end === pos) return null;
	const content = text.slice(pos, end);
	return {
		end,
		safe: isSafeRelaxedCredentialContent(content),
		replacement: '[redacted]'
	};
}

interface RelaxedContainerResult {
	replacement: string;
	changed: boolean;
	malformed: boolean;
}

function malformedRelaxedContainerResult(jsonContext: boolean): RelaxedContainerResult {
	return {
		replacement: jsonContext ? '"[redacted]"' : '[redacted]',
		changed: true,
		malformed: true
	};
}

function ensureJsonReplacement(replacement: string): string {
	if (replacement.startsWith('"') || replacement.startsWith("'")) return replacement;
	return `"${replacement.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
}

function validateRelaxedObjectMembers(
	text: string,
	start: number,
	close: number,
	depth = 0
): boolean {
	if (depth > 8) return true;
	let i = start + 1;
	let expectingMember = true;
	while (i < close) {
		while (
			i < close &&
			(text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')
		) {
			i += 1;
		}
		if (i >= close) return false;
		if (text[i] === ',') {
			if (expectingMember) return true;
			expectingMember = true;
			i += 1;
			continue;
		}
		if (!expectingMember) return true;
		const assignment = matchKeyAssignmentAt(text, i);
		if (!assignment || assignment.valueStart > close) return true;
		if (
			!isSensitiveDiagnosticKey(assignment.key) &&
			!isSafeRelaxedContainerKey(assignment.key)
		) {
			return true;
		}
		const valueStart = assignment.valueStart;
		if (valueStart >= close) return true;
		const ch = text[valueStart];
		if (ch === '{' || ch === '[') {
			const valueClose = findMatchingStructuredClose(text, valueStart);
			if (valueClose === -1 || valueClose > close) return true;
			const nestedMalformed =
				ch === '{'
					? validateRelaxedObjectMembers(text, valueStart, valueClose, depth + 1)
					: validateRelaxedArrayMembers(text, valueStart, valueClose, depth + 1);
			if (nestedMalformed) return true;
			i = valueClose + 1;
		} else if (ch === '"' || ch === "'" || ch === '`') {
			let end = -1;
			if (ch === '`') {
				const quoteClose = findEmbeddedQuoteEnd(text, valueStart, '`');
				if (quoteClose !== -1) end = quoteClose + 1;
			} else {
				const quoted = readQuotedStringAt(text, valueStart);
				if (quoted) end = quoted.end;
			}
			if (end === -1 || end > close) return true;
			i = end;
		} else {
			const scalar = inspectRelaxedScalarAt(text, valueStart, close);
			if (!scalar || scalar.end <= valueStart || scalar.end > close) return true;
			i = scalar.end;
		}
		expectingMember = false;
	}
	return false;
}

function validateRelaxedArrayMembers(
	text: string,
	start: number,
	close: number,
	depth = 0
): boolean {
	if (depth > 8) return true;
	let i = start + 1;
	while (i < close) {
		while (
			i < close &&
			(text[i] === ' ' ||
				text[i] === '\t' ||
				text[i] === '\n' ||
				text[i] === '\r' ||
				text[i] === ',')
		) {
			i += 1;
		}
		if (i >= close) break;
		const ch = text[i];
		if (ch === '{' || ch === '[') {
			const valueClose = findMatchingStructuredClose(text, i);
			if (valueClose === -1 || valueClose > close) return true;
			const nestedMalformed =
				ch === '{'
					? validateRelaxedObjectMembers(text, i, valueClose, depth + 1)
					: validateRelaxedArrayMembers(text, i, valueClose, depth + 1);
			if (nestedMalformed) return true;
			i = valueClose + 1;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') {
			let end = -1;
			if (ch === '`') {
				const quoteClose = findEmbeddedQuoteEnd(text, i, '`');
				if (quoteClose !== -1) end = quoteClose + 1;
			} else {
				const quoted = readQuotedStringAt(text, i);
				if (quoted) end = quoted.end;
			}
			if (end === -1 || end > close) return true;
			i = end;
			continue;
		}
		const scalar = inspectRelaxedScalarAt(text, i, close);
		if (!scalar || scalar.end <= i || scalar.end > close) return true;
		i = scalar.end;
	}
	return false;
}

function redactRelaxedContainer(
	text: string,
	start: number,
	close: number,
	depth = 0,
	jsonContext = false
): RelaxedContainerResult {
	const original = text.slice(start, close + 1);
	if (depth > 8 || start >= close) {
		return { replacement: original, changed: false, malformed: false };
	}
	const open = text[start];
	if (open === '[') {
		if (validateRelaxedArrayMembers(text, start, close, depth)) {
			return malformedRelaxedContainerResult(jsonContext);
		}
		const inner = text.slice(start + 1, close);
		const trimmedStart = inner.trimStart();
		const firstInner = trimmedStart[0];
		const looksStructural =
			firstInner === undefined ||
			firstInner === '"' ||
			firstInner === "'" ||
			firstInner === '{' ||
			firstInner === '[' ||
			/^[+-]?(?:\d|\.\d|true\b|false\b|null\b)/.test(trimmedStart);
		if (!looksStructural) {
			let unsafe = false;
			let scan = start + 1;
			while (scan < close) {
				const ch = text[scan];
				if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === ',') {
					scan += 1;
					continue;
				}
				if (ch === '{' || ch === '[') {
					const nestedClose = findMatchingStructuredClose(text, scan);
					if (nestedClose !== -1 && nestedClose <= close) {
						const nested = redactRelaxedContainer(
							text,
							scan,
							nestedClose,
							depth + 1,
							jsonContext
						);
						if (nested.malformed) return malformedRelaxedContainerResult(jsonContext);
						if (nested.changed) unsafe = true;
						scan = nestedClose + 1;
						continue;
					}
				}
				const scalar = inspectRelaxedScalarAt(text, scan, close);
				if (scalar) {
					if (!scalar.safe) unsafe = true;
					scan = scalar.end;
					continue;
				}
				scan += 1;
			}
			if (unsafe) {
				return {
					replacement: jsonContext ? '"[redacted]"' : '[redacted]',
					changed: true,
					malformed: false
				};
			}
			return { replacement: original, changed: false, malformed: false };
		}
		let result = '[';
		let last = start + 1;
		let changed = false;
		let i = start + 1;
		while (i < close) {
			const ch = text[i];
			if (ch === '{' || ch === '[') {
				const nestedClose = findMatchingStructuredClose(text, i);
				if (nestedClose !== -1 && nestedClose <= close) {
					const nested = redactRelaxedContainer(
						text,
						i,
						nestedClose,
						depth + 1,
						jsonContext
					);
					if (nested.malformed) return malformedRelaxedContainerResult(jsonContext);
					if (nested.changed) {
						result += text.slice(last, i) + nested.replacement;
						last = nestedClose + 1;
						changed = true;
					}
					i = nestedClose + 1;
					continue;
				}
			}
			if (ch !== ' ' && ch !== '\t' && ch !== '\n' && ch !== '\r' && ch !== ',') {
				const scalar = inspectRelaxedScalarAt(text, i, close);
				if (scalar) {
					if (!scalar.safe) {
						result +=
							text.slice(last, i) +
							(jsonContext ? ensureJsonReplacement(scalar.replacement) : scalar.replacement);
						last = scalar.end;
						changed = true;
					}
					i = scalar.end;
					continue;
				}
			}
			i += 1;
		}
		result += text.slice(last, close + 1);
		return { replacement: result, changed, malformed: false };
	}

	if (open === '{') {
		if (validateRelaxedObjectMembers(text, start, close, depth)) {
			return malformedRelaxedContainerResult(jsonContext);
		}
		let result = '{';
		let last = start + 1;
		let changed = false;
		let i = start + 1;
		while (i < close) {
			const assignment = matchKeyAssignmentAt(text, i);
			if (assignment && assignment.valueStart <= close) {
				const first = text[assignment.valueStart];
				const keySensitive = isSensitiveDiagnosticKey(assignment.key);
				const keyRelaxed = isRelaxedCredentialKey(assignment.key);
				if (first === '{' || first === '[') {
					const nestedClose = findMatchingStructuredClose(text, assignment.valueStart);
					if (nestedClose !== -1 && nestedClose <= close) {
						if (keySensitive && !keyRelaxed) {
							result +=
								text.slice(last, assignment.valueStart) +
								(jsonContext ? '"[redacted]"' : '[redacted]');
							last = nestedClose + 1;
							changed = true;
							i = nestedClose + 1;
							continue;
						}
						const nested = redactRelaxedContainer(
							text,
							assignment.valueStart,
							nestedClose,
							depth + 1,
							jsonContext
						);
						if (nested.malformed) return malformedRelaxedContainerResult(jsonContext);
						if (nested.changed) {
							result += text.slice(last, assignment.valueStart) + nested.replacement;
							last = nestedClose + 1;
							changed = true;
						}
						i = nestedClose + 1;
						continue;
					}
				}
				if (assignment.valueStart < close) {
					const scalar = inspectRelaxedScalarAt(text, assignment.valueStart, close);
					if (scalar) {
						if (keySensitive && !keyRelaxed) {
							result +=
								text.slice(last, assignment.valueStart) +
								(jsonContext ? ensureJsonReplacement(scalar.replacement) : scalar.replacement);
							last = scalar.end;
							changed = true;
						} else if (!scalar.safe) {
							result +=
								text.slice(last, assignment.valueStart) +
								(jsonContext ? ensureJsonReplacement(scalar.replacement) : scalar.replacement);
							last = scalar.end;
							changed = true;
						}
						i = scalar.end;
						continue;
					}
				}
			}
			const ch = text[i];
			if (ch === '"' || ch === "'") {
				const quoted = readQuotedStringAt(text, i);
				if (quoted) {
					i = quoted.end;
					continue;
				}
			}
			i += 1;
		}
		result += text.slice(last, close + 1);
		return { replacement: result, changed, malformed: false };
	}

	return { replacement: original, changed: false, malformed: false };
}

interface RelaxedCredentialValueScan {
	credentialLike: boolean;
	end: number;
	malformedContainer: boolean;
	onlyContainer: boolean;
	containerStart: number;
	containerEnd: number;
	singleQuoted: boolean;
	quoteChar: string;
}

function isRelaxedValueBoundaryAt(text: string, index: number): boolean {
	if (index >= text.length) return true;
	const ch = text[index];
	if (ch === ')' || ch === ']' || ch === '}' || ch === '#') return true;
	if (looksLikeCliFlagAt(text, index)) return true;
	return false;
}

interface RelaxedSiblingAssignmentScan {
	end: number;
	safe: boolean;
}

function isRecognizedSafeRelaxedSiblingKey(key: string): boolean {
	if (isSensitiveDiagnosticKey(key)) return false;
	return isDiagnosticFieldKey(key) || isSafeRelaxedContainerKey(key);
}

function scanRelaxedSiblingAssignmentAt(
	text: string,
	index: number
): RelaxedSiblingAssignmentScan | null {
	const keyToken = readKeyTokenAt(text, index);
	if (!keyToken) return null;
	const separator = readAssignmentSeparatorAfter(text, keyToken.end);
	if (!separator) return null;
	let valueStart = separator.separatorIndex + 1;
	while (
		valueStart < text.length &&
		(text[valueStart] === ' ' || text[valueStart] === '\t')
	) {
		valueStart += 1;
	}
	const keySafe = isRecognizedSafeRelaxedSiblingKey(keyToken.key);
	if (
		valueStart >= text.length ||
		text[valueStart] === '\n' ||
		text[valueStart] === '\r' ||
		text[valueStart] === '#' ||
		text[valueStart] === ',' ||
		text[valueStart] === ';' ||
		text[valueStart] === ')' ||
		text[valueStart] === ']' ||
		text[valueStart] === '}'
	) {
		return { end: valueStart, safe: keySafe };
	}
	let end = valueStart;
	let valueSafe = false;
	const ch = text[valueStart];
	if (ch === '"' || ch === "'") {
		const quoted = readQuotedStringAt(text, valueStart);
		if (!quoted) {
			end = valueStart;
			while (end < text.length && text[end] !== '\n' && text[end] !== '\r') end += 1;
		} else {
			end = quoted.end;
			valueSafe = isSafeRelaxedCredentialContent(quoted.content);
		}
	} else if (ch === '`') {
		const close = findEmbeddedQuoteEnd(text, valueStart, '`');
		if (close === -1) {
			end = valueStart;
			while (end < text.length && text[end] !== '\n' && text[end] !== '\r') end += 1;
		} else {
			end = close + 1;
		}
	} else if (ch === '(') {
		const close = findParenthesizedAnnotationClose(text, valueStart);
		if (close === -1) {
			end = valueStart;
			while (end < text.length && text[end] !== '\n' && text[end] !== '\r') end += 1;
		} else {
			end = close + 1;
			valueSafe = isSafeParenthesizedRelaxedAnnotation(text.slice(valueStart + 1, close));
		}
	} else if (ch === '{' || ch === '[') {
		const close = findMatchingStructuredClose(text, valueStart);
		if (close === -1) {
			end = valueStart;
			while (end < text.length && text[end] !== '\n' && text[end] !== '\r') end += 1;
		} else {
			end = close + 1;
		}
	} else if (ch === '\\') {
		end = Math.min(valueStart + 1, text.length);
	} else {
		let tokenEnd = valueStart;
		while (tokenEnd < text.length) {
			const c = text[tokenEnd];
			if (
				c === ' ' ||
				c === '\t' ||
				c === '\n' ||
				c === '\r' ||
				c === ',' ||
				c === ';' ||
				c === '&' ||
				c === ')' ||
				c === ']' ||
				c === '}' ||
				c === '(' ||
				c === '{' ||
				c === '[' ||
				c === '"' ||
				c === "'" ||
				c === '`'
			) {
				break;
			}
			tokenEnd += 1;
		}
		if (tokenEnd === valueStart) tokenEnd = Math.min(valueStart + 1, text.length);
		valueSafe = isSafeRelaxedCredentialContent(text.slice(valueStart, tokenEnd));
		end = tokenEnd;
	}
	return { end, safe: keySafe && valueSafe };
}

function scanRelaxedCredentialValue(
	text: string,
	rawValueStart: number
): RelaxedCredentialValueScan {
	const empty: RelaxedCredentialValueScan = {
		credentialLike: false,
		end: rawValueStart,
		malformedContainer: false,
		onlyContainer: false,
		containerStart: rawValueStart,
		containerEnd: rawValueStart,
		singleQuoted: false,
		quoteChar: ''
	};
	let pos = rawValueStart;
	while (pos < text.length && (text[pos] === ' ' || text[pos] === '\t')) pos += 1;
	if (pos >= text.length) return empty;
	const firstChar = text[pos];
	if (
		firstChar === '\n' ||
		firstChar === '\r' ||
		firstChar === '#' ||
		firstChar === ',' ||
		firstChar === ';' ||
		firstChar === ')' ||
		firstChar === ']' ||
		firstChar === '}'
	) {
		return empty;
	}
	if (isRelaxedValueBoundaryAt(text, pos)) return empty;
	let i = pos;
	let unsafe = false;
	let malformedContainer = false;
	let lastEnd = pos;
	let lastUnsafeEnd = pos;
	let itemCount = 0;
	let firstKind: 'container' | 'quoted' | 'scalar' | null = null;
	let firstStart = pos;
	let firstEnd = pos;
	let firstQuote = '';
	while (i < text.length) {
		while (
			i < text.length &&
			(text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')
		) {
			i += 1;
		}
		if (i >= text.length) break;
		if (text[i] === '#') break;
		if (isRelaxedValueBoundaryAt(text, i)) break;
		const sibling = scanRelaxedSiblingAssignmentAt(text, i);
		if (sibling) {
			if (!sibling.safe) {
				unsafe = true;
				lastUnsafeEnd = sibling.end;
			}
			lastEnd = sibling.end;
			i = sibling.end;
			continue;
		}
		const ch = text[i];
		if (ch === ',' || ch === ';' || ch === '&') {
			let next = i + 1;
			while (next < text.length && (text[next] === ' ' || text[next] === '\t')) next += 1;
			if (next >= text.length) break;
			if (isRelaxedValueBoundaryAt(text, next)) break;
			i += 1;
			continue;
		}
		if (ch === '(') {
			const annotationClose = findParenthesizedAnnotationClose(text, i);
			if (annotationClose === -1) {
				unsafe = true;
				let end = i + 1;
				while (end < text.length && text[end] !== '\n' && text[end] !== '\r') end += 1;
				if (itemCount === 0) {
					firstKind = 'scalar';
					firstStart = i;
					firstEnd = end;
				}
				itemCount += 1;
				lastEnd = end;
				lastUnsafeEnd = end;
				i = end;
				break;
			}
			if (!isSafeParenthesizedRelaxedAnnotation(text.slice(i + 1, annotationClose))) {
				unsafe = true;
				lastUnsafeEnd = annotationClose + 1;
			} else if (unsafe) {
				// A parenthesized annotation following an unsafe value is still
				// part of the relaxed credential RHS (`pass = hunter2 (ok)`).
				lastUnsafeEnd = annotationClose + 1;
			}
			if (itemCount === 0) {
				firstKind = 'scalar';
				firstStart = i;
				firstEnd = annotationClose + 1;
			}
			itemCount += 1;
			lastEnd = annotationClose + 1;
			i = annotationClose + 1;
			continue;
		}
		if (ch === ')' || ch === ']' || ch === '}') break;
		if (ch === '"' || ch === "'" || ch === '`') {
			let content = '';
			let end = -1;
			let closed = false;
			if (ch === '`') {
				const close = findEmbeddedQuoteEnd(text, i, '`');
				if (close !== -1) {
					closed = true;
					content = text.slice(i + 1, close);
					end = close + 1;
				}
			} else {
				const quoted = readQuotedStringAt(text, i);
				if (quoted) {
					closed = true;
					content = quoted.content;
					end = quoted.end;
				}
			}
			if (!closed) {
				const lineBreak = text.slice(i).search(/[\r\n]/);
				end = lineBreak === -1 ? text.length : i + lineBreak;
				unsafe = true;
				lastUnsafeEnd = end;
				if (itemCount === 0) {
					firstKind = 'quoted';
					firstStart = i;
					firstEnd = end;
					firstQuote = ch;
				}
				itemCount += 1;
				lastEnd = end;
				break;
			}
			if (!isSafeRelaxedCredentialContent(content)) {
				unsafe = true;
				lastUnsafeEnd = end;
			}
			if (itemCount === 0) {
				firstKind = 'quoted';
				firstStart = i;
				firstEnd = end;
				firstQuote = ch;
			}
			itemCount += 1;
			lastEnd = end;
			i = end;
			continue;
		}
		if (ch === '{' || ch === '[') {
			const close = findMatchingStructuredClose(text, i);
			if (close === -1) {
				malformedContainer = true;
				unsafe = true;
				if (itemCount === 0) {
					firstKind = 'container';
					firstStart = i;
					firstEnd = text.length;
				}
				itemCount += 1;
				lastEnd = text.length;
				lastUnsafeEnd = text.length;
				break;
			}
			const relaxedContainer = redactRelaxedContainer(text, i, close, 0, false);
			if (relaxedContainer.malformed) malformedContainer = true;
			if (relaxedContainer.changed || relaxedContainer.malformed) {
				unsafe = true;
				lastUnsafeEnd = close + 1;
			}
			if (itemCount === 0) {
				firstKind = 'container';
				firstStart = i;
				firstEnd = close + 1;
			}
			itemCount += 1;
			lastEnd = close + 1;
			i = close + 1;
			continue;
		}
		let end = i;
		while (end < text.length) {
			const c = text[end];
			if (
				c === ' ' ||
				c === '\t' ||
				c === '\n' ||
				c === '\r' ||
				c === ',' ||
				c === ';' ||
				c === '&' ||
				c === ')' ||
				c === ']' ||
				c === '}' ||
				c === '(' ||
				c === '{' ||
				c === '[' ||
				c === '"' ||
				c === "'" ||
				c === '`'
			) {
				break;
			}
			end += 1;
		}
		if (end === i) end = i + 1;
		const token = text.slice(i, end);
		if (!isSafeRelaxedCredentialContent(token)) {
			unsafe = true;
			lastUnsafeEnd = end;
		}
		if (itemCount === 0) {
			firstKind = 'scalar';
			firstStart = i;
			firstEnd = end;
		}
		itemCount += 1;
		lastEnd = end;
		i = end;
	}
	return {
		credentialLike: unsafe,
		end: unsafe ? lastUnsafeEnd : lastEnd,
		malformedContainer,
		onlyContainer: itemCount === 1 && firstKind === 'container',
		containerStart: firstStart,
		containerEnd: firstEnd,
		singleQuoted: itemCount === 1 && firstKind === 'quoted',
		quoteChar: firstQuote
	};
}

function isCredentialLikeRelaxedKeyValue(text: string, rawValueStart: number): boolean {
	return scanRelaxedCredentialValue(text, rawValueStart).credentialLike;
}

function relaxedCredentialReplacement(scan: RelaxedCredentialValueScan): string {
	if (scan.singleQuoted) {
		return `${scan.quoteChar}[redacted]${scan.quoteChar}`;
	}
	return '[redacted]';
}

const passSafeContextWords = new Set([
	'rate',
	'average',
	'percent',
	'percentage',
	'score',
	'ratio',
	'threshold',
	'ok',
	'expired',
	'used',
	'remaining',
	'ttl',
	'status',
	'mode',
	'state',
	'count',
	'total',
	'max',
	'min',
	'avg',
	'length',
	'num',
	'number',
	'limit',
	'enabled',
	'disabled',
	'required',
	'optional',
	'active',
	'inactive',
	'failed',
	'error',
	'success'
]);

const authSafeContextWords = new Set([
	'rate',
	'average',
	'percent',
	'percentage',
	'score',
	'ratio',
	'threshold',
	'ok',
	'expired',
	'used',
	'remaining',
	'ttl',
	'status',
	'mode',
	'state',
	'provider',
	'method',
	'scheme',
	'type',
	'flow',
	'kind',
	'mechanism',
	'count',
	'total',
	'limit',
	'max',
	'min',
	'avg',
	'length',
	'num',
	'number',
	'enabled',
	'disabled',
	'required',
	'optional',
	'active',
	'inactive',
	'failed',
	'error',
	'success'
]);

// Keys permitted inside relaxed auth/pass containers. Values are still
// validated/redacted recursively; arbitrary bare or unrecognized members fail
// closed in the container validator.
function isSafeRelaxedContainerKey(key: string): boolean {
	const lower = key.toLowerCase();
	if (safeRelaxedCredentialValues.has(lower)) return true;
	if (authSafeContextWords.has(lower) || passSafeContextWords.has(lower)) return true;
	if (environmentBuiltinProseWords.has(lower)) return true;
	if (diagnosticFieldWords.has(lower)) return true;
	return lower === 'value' || lower === 'name';
}

const identifierCompoundLexiconWords = new Set([
	'word',
	'hash',
	'code',
	'value',
	'string',
	'phrase',
	'salt',
	'digest',
	'key',
	'keys',
	'api',
	'url',
	'user',
	'db',
	'basic',
	'proxy',
	'id',
	'name',
	'data',
	'field',
	'raw',
	'plain',
	'encrypted',
	'config',
	'env',
	'var',
	'input',
	'output',
	'credential',
	'secret',
	'token',
	'password',
	'passphrase',
	'authorization',
	'cookie',
	'session'
]);

const safeIdentifierLexemes = new Set([
	'tokenize',
	'tokenized',
	'tokenizes',
	'tokenizing',
	'tokenization',
	'tokenizer',
	'tokenizers',
	'passwordless',
	'secretary',
	'secretaries',
	'secretarial',
	'secretive',
	'author',
	'authors',
	'authority',
	'authorities',
	'authentic',
	'authenticity',
	'authenticate',
	'authenticated',
	'authenticates',
	'authenticating',
	'authentication',
	'authentications',
	'authorize',
	'authorized',
	'authorizes',
	'authorizing',
	'config',
	'mode',
	'enabled',
	'general',
	'extended'
]);

const passAuthCredentialSuffixWords = new Set([
	'word',
	'words',
	'hash',
	'hashes',
	'code',
	'codes',
	'salt',
	'salts',
	'digest',
	'digests',
	'value',
	'values',
	'string',
	'strings',
	'phrase',
	'phrases',
	'key',
	'keys',
	'secret',
	'secrets',
	'token',
	'tokens',
	'credential',
	'credentials',
	'password',
	'passwords',
	'passwd',
	'passphrase',
	'passphrases',
	'pin',
	'pins',
	'pwd',
	'pwds',
	'otp',
	'otps',
	'jwt',
	'jwts',
	'seed',
	'seeds',
	'cert',
	'certs',
	'certificate',
	'certificates',
	'privatekey',
	'privatekeys',
	'publickey',
	'publickeys',
	'bearer',
	'basic',
	'login',
	'logins',
	'signature',
	'signatures',
	'mac',
	'macs',
	'nonce',
	'nonces',
	'auth',
	'access',
	'refresh',
	'clientsecret',
	'clientsecrets',
	'authorization',
	'cookie',
	'cookies',
	'session',
	'sessions',
	'header',
	'headers'
]);

// `password` can otherwise decompose into the shorter `pass` + `word`
// lexemes, which lets a leading safe-context metric hide the credential stem.
// Keep these compound credential lexemes preferred during segmentation.
const compoundCredentialLexemes = new Set([
	'password',
	'passwords',
	'passwd',
	'passphrase',
	'passphrases'
]);

const identifierSegmentationVocabulary = new Set<string>([
	...sensitiveIdentifierWords,
	...passSafeContextWords,
	...authSafeContextWords,
	...counterMetricWords,
	...diagnosticFieldWords,
	...identifierCompoundLexiconWords,
	...safeIdentifierLexemes,
	'auth',
	'pass'
]);
for (const [first, second] of sensitiveKeyPairs) {
	identifierSegmentationVocabulary.add(first);
	identifierSegmentationVocabulary.add(second);
}
const identifierSegmentationMaxWordLength = Math.max(
	...Array.from(identifierSegmentationVocabulary, (word) => word.length)
);

function segmentCollapsedIdentifier(collapsed: string): string[] | null {
	if (!collapsed) return null;
	const size = collapsed.length + 1;
	const bestSafeChars = new Array<number>(size).fill(-1);
	const bestCompoundCredentialChars = new Array<number>(size).fill(-1);
	const bestCount = new Array<number>(size).fill(-1);
	const bestPrev = new Array<number>(size).fill(-1);
	const bestWord = new Array<string>(size).fill('');
	bestSafeChars[0] = 0;
	bestCompoundCredentialChars[0] = 0;
	bestCount[0] = 0;
	for (let start = 0; start < collapsed.length; start += 1) {
		if (bestCount[start] < 0) continue;
		const maxEnd = Math.min(
			collapsed.length,
			start + identifierSegmentationMaxWordLength
		);
		for (let end = start + 1; end <= maxEnd; end += 1) {
			const word = collapsed.slice(start, end);
			if (!identifierSegmentationVocabulary.has(word)) continue;
			// Prefer safe longer lexemes (for example `tokenizer` over a shorter
			// `token` prefix), then explicit credential compounds over `pass`+`word`,
			// then maximize segment coverage within tokens.
			const safeChars =
				bestSafeChars[start] + (safeIdentifierLexemes.has(word) ? word.length : 0);
			const compoundCredentialChars =
				bestCompoundCredentialChars[start] +
				(compoundCredentialLexemes.has(word) ? word.length : 0);
			const count = bestCount[start] + 1;
			if (
				safeChars > bestSafeChars[end] ||
				(safeChars === bestSafeChars[end] &&
					(compoundCredentialChars > bestCompoundCredentialChars[end] ||
						(compoundCredentialChars === bestCompoundCredentialChars[end] &&
							count > bestCount[end])))
			) {
				bestSafeChars[end] = safeChars;
				bestCompoundCredentialChars[end] = compoundCredentialChars;
				bestCount[end] = count;
				bestPrev[end] = start;
				bestWord[end] = word;
			}
		}
	}
	if (bestCount[collapsed.length] <= 0) return null;
	const words: string[] = [];
	let cursor = collapsed.length;
	while (cursor > 0) {
		words.push(bestWord[cursor]);
		cursor = bestPrev[cursor];
	}
	words.reverse();
	return words;
}

const safeNormalizedIdentifierExemptions = new Set([
	'tokenizer',
	'passwordless',
	'secretary',
	'secretive'
]);

const credentialIdentifierStems = Array.from(
	new Set([
		...sensitiveIdentifierWords,
		...sensitiveKeyPairs.map(([first, second]) => `${first}${second}`),
		...Array.from(passAuthCredentialSuffixWords).flatMap((suffix) => [
			`pass${suffix}`,
			`auth${suffix}`
		])
	])
);

const safeIdentifierLexemesLongestFirst = Array.from(safeIdentifierLexemes).sort(
	(first, second) => second.length - first.length
);

function maskSafeIdentifierLexemes(normalized: string): string {
	let masked = '';
	let index = 0;
	while (index < normalized.length) {
		let matched = '';
		for (const lexeme of safeIdentifierLexemesLongestFirst) {
			if (normalized.startsWith(lexeme, index)) {
				matched = lexeme;
				break;
			}
		}
		if (
			matched &&
			!credentialIdentifierStems.some(
				(stem) => stem.length >= matched.length && normalized.startsWith(stem, index)
			)
		) {
			masked += '\u0000'.repeat(matched.length);
			index += matched.length;
			continue;
		}
		masked += normalized[index];
		index += 1;
	}
	return masked;
}

function normalizedIdentifierContainsCredentialStem(normalized: string): boolean {
	const masked = maskSafeIdentifierLexemes(normalized);
	return credentialIdentifierStems.some((stem) => masked.includes(stem));
}

const collapsedPassAuthCredentialPattern = /(?:passwd|password|passphrase|pass|auth)[a-z0-9]/;

function normalizedIdentifierContainsPassAuthCredential(normalized: string): boolean {
	return collapsedPassAuthCredentialPattern.test(maskSafeIdentifierLexemes(normalized));
}

function identifierWordsAreSensitive(words: string[]): boolean {
	if (words.length === 0) return false;
	for (let i = 0; i < words.length; i += 1) {
		const word = words[i];
		if (word !== 'pass' && word !== 'auth') continue;
		const previous = words[i - 1] ?? '';
		const next = words[i + 1] ?? '';
		if (
			word === 'pass' &&
			(next === 'word' || next === 'phrase' || next === 'phrases')
		) {
			return true;
		}
		if (
			next === 'keys' &&
			(counterMetricWords.has(previous) || counterMetricWords.has(words[i + 2] ?? ''))
		) {
			continue;
		}
		const safeContext = word === 'pass' ? passSafeContextWords : authSafeContextWords;
		let hasSafeContextNeighbor = false;
		let hasUnsafeNeighbor = false;
		if (previous) {
			if (safeContext.has(previous)) hasSafeContextNeighbor = true;
			else hasUnsafeNeighbor = true;
		}
		if (next) {
			if (safeContext.has(next)) hasSafeContextNeighbor = true;
			else hasUnsafeNeighbor = true;
		}
		if (hasSafeContextNeighbor && !hasUnsafeNeighbor) continue;
		return true;
	}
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

function segmentedIdentifierHasPassAuthKeyMetricExemption(words: string[]): boolean {
	for (let i = 0; i < words.length - 1; i += 1) {
		if (words[i] !== 'pass' && words[i] !== 'auth') continue;
		if (words[i + 1] !== 'keys') continue;
		if (
			counterMetricWords.has(words[i - 1] ?? '') ||
			counterMetricWords.has(words[i + 2] ?? '')
		) {
			return true;
		}
	}
	return false;
}

function normalizedIdentifierSensitivity(name: string): boolean | null {
	const collapsed = name.toLowerCase().replace(/[^a-z0-9]+/g, '');
	if (!collapsed) return false;
	if (sensitiveIdentifierWords.has(collapsed)) return true;
	if (sensitiveKeyPairs.some(([first, second]) => collapsed === `${first}${second}`)) {
		return true;
	}
	if (safeNormalizedIdentifierExemptions.has(collapsed)) return false;
	const segmented = segmentCollapsedIdentifier(collapsed);
	if (segmented !== null) {
		if (identifierWordsAreSensitive(segmented)) return true;
		if (
			segmented.some((word) => word === 'pass' || word === 'auth') &&
			!segmentedIdentifierHasPassAuthKeyMetricExemption(segmented) &&
			normalizedIdentifierContainsCredentialStem(collapsed)
		) {
			return true;
		}
		return false;
	}
	const withoutDigits = collapsed.replace(/[0-9]/g, '');
	if (withoutDigits && withoutDigits !== collapsed) {
		if (safeNormalizedIdentifierExemptions.has(withoutDigits)) return false;
		if (sensitiveIdentifierWords.has(withoutDigits)) return true;
		if (sensitiveKeyPairs.some(([first, second]) => withoutDigits === `${first}${second}`)) {
			return true;
		}
		const digitlessSegmented = segmentCollapsedIdentifier(withoutDigits);
		if (digitlessSegmented !== null) {
			if (identifierWordsAreSensitive(digitlessSegmented)) return true;
			if (
				digitlessSegmented.some((word) => word === 'pass' || word === 'auth') &&
				!segmentedIdentifierHasPassAuthKeyMetricExemption(digitlessSegmented) &&
				normalizedIdentifierContainsCredentialStem(withoutDigits)
			) {
				return true;
			}
			return false;
		}
	}
	if (
		normalizedIdentifierContainsCredentialStem(collapsed) ||
		(withoutDigits !== collapsed &&
			normalizedIdentifierContainsCredentialStem(withoutDigits))
	) {
		return true;
	}
	const fallbackNormalized =
		withoutDigits && withoutDigits !== collapsed ? withoutDigits : collapsed;
	if (normalizedIdentifierContainsPassAuthCredential(fallbackNormalized)) {
		return true;
	}
	return null;
}

function isSensitiveIdentifier(name: string): boolean {
	if (isRelaxedCredentialKey(name)) return true;
	// Normalize mixed-case identifiers before trusting camel-case split
	// boundaries. This preserves recognized safe lexemes (`tokenizer`,
	// `passwordless`, `secretive`, ...) and metric exemptions even when their
	// internal capitalization is abnormal (`passWoRDlessMoDe`, `mAX_TOKENS`).
	const normalized = normalizedIdentifierSensitivity(name);
	if (normalized !== null) return normalized;
	const words = splitIdentifierWords(name);
	if (identifierWordsAreSensitive(words)) return true;
	const lowerWords = splitIdentifierWords(name.toLowerCase());
	if (
		lowerWords.join('\u0000') !== words.join('\u0000') &&
		identifierWordsAreSensitive(lowerWords)
	) {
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
	name: string;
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
	if (isRelaxedCredentialKey(flagName) && !isCredentialLikeRelaxedKeyValue(text, pos)) {
		return null;
	}
	return { valueStart: pos, spaced, name: flagName };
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

function isAuthCredentialContainer(key: string, firstValueChar: string | undefined): boolean {
	// `auth` commonly names a structured object whose nested credentials are
	// redacted in place (`"auth": {"credentials": ..., "mode": "oauth"}`).
	return key.toLowerCase() === 'auth' && (firstValueChar === '{' || firstValueChar === '[');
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
 * placeholders before scanning for dangerous shell assignment/env syntax.
 * This keeps credential-header punctuation/values from looking like shell
 * syntax while leaving tail assignments and siblings visible to the detector.
 */
function maskSensitiveCredentialValuesInLine(line: string): string {
	let result = '';
	let lastEmit = 0;
	let i = 0;
	while (i < line.length) {
		const cli = matchCliFlagAt(line, i);
		if (cli) {
			if (isRelaxedCredentialKey(cli.name)) {
				const scan = scanRelaxedCredentialValue(line, cli.valueStart);
				if (scan.malformedContainer) {
					result +=
						line.slice(lastEmit, cli.valueStart) +
						maskSpan(line, cli.valueStart, line.length);
					lastEmit = line.length;
					i = line.length;
					continue;
				}
				if (scan.credentialLike) {
					const end = Math.min(scan.end, line.length);
					result +=
						line.slice(lastEmit, cli.valueStart) + maskSpan(line, cli.valueStart, end);
					lastEmit = end;
					i = end;
					continue;
				}
			}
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
			if (isRelaxedCredentialKey(assignment.key)) {
				const scan = scanRelaxedCredentialValue(line, assignment.valueStart);
				if (scan.malformedContainer) {
					result +=
						line.slice(lastEmit, assignment.valueStart) +
						maskSpan(line, assignment.valueStart, line.length);
					lastEmit = line.length;
					i = line.length;
					continue;
				}
				if (!scan.credentialLike) {
					i += 1;
					continue;
				}
				const end = Math.min(scan.end, line.length);
				result +=
					line.slice(lastEmit, assignment.valueStart) +
					maskSpan(line, assignment.valueStart, end);
				lastEmit = end;
				i = end;
				continue;
			}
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
			if (isAuthCredentialContainer(assignment.key, firstValueChar)) {
				i += 1;
				continue;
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
	const jsonDocument = isValidJsonDocumentText(text);
	let result = '';
	let lastEmit = 0;
	let i = 0;
	while (i < text.length) {
		const cli = matchCliFlagAt(text, i);
		if (cli) {
			if (isRelaxedCredentialKey(cli.name)) {
				const scan = scanRelaxedCredentialValue(text, cli.valueStart);
				if (scan.malformedContainer) return redactedEnvironmentDump;
				if (scan.credentialLike) {
					let replacement: string;
					if (scan.onlyContainer) {
						replacement = redactRelaxedContainer(
							text,
							scan.containerStart,
							scan.containerEnd - 1,
							0,
							jsonDocument
						).replacement;
					} else {
						replacement = relaxedCredentialReplacement(scan);
					}
					result += text.slice(lastEmit, cli.valueStart) + replacement;
					lastEmit = scan.end;
					i = scan.end;
					continue;
				}
			}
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
			if (isRelaxedCredentialKey(assignment.key)) {
				const scan = scanRelaxedCredentialValue(text, assignment.valueStart);
				if (scan.malformedContainer) return redactedEnvironmentDump;
				if (!scan.credentialLike) {
					i += 1;
					continue;
				}
				let replacement: string;
				let end: number;
				if (scan.onlyContainer) {
					replacement = redactRelaxedContainer(
						text,
						scan.containerStart,
						scan.containerEnd - 1,
						0,
						jsonDocument
					).replacement;
					end = scan.containerEnd;
				} else {
					replacement = relaxedCredentialReplacement(scan);
					if (jsonDocument && assignment.quotedKey) {
						replacement = ensureJsonReplacement(replacement);
					}
					end = scan.end;
				}
				result += text.slice(lastEmit, assignment.valueStart) + replacement;
				lastEmit = end;
				i = end;
				continue;
			}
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
					const replacement =
						jsonDocument && assignment.quotedKey
							? ensureJsonReplacement(headerRedaction.replacement)
							: headerRedaction.replacement;
					result += text.slice(lastEmit, assignment.valueStart) + replacement;
					lastEmit = headerRedaction.end;
					i = headerRedaction.end;
					continue;
				}
			}
			if (isAuthCredentialContainer(assignment.key, firstValueChar)) {
				i += 1;
				continue;
			}
			const spacedEquals = assignment.separator === '=' && assignment.spaced;
			const redaction = redactSensitiveValue(text, assignment.valueStart, {
				spaced: assignment.spaced,
				allowSiblingFlag: spacedEquals,
				allowSiblingAssignment: spacedEquals
			});
			if (redaction) {
				const replacement =
					jsonDocument && assignment.quotedKey
						? ensureJsonReplacement(redaction.replacement)
						: redaction.replacement;
				result += text.slice(lastEmit, assignment.valueStart) + replacement;
				lastEmit = redaction.end;
				i = redaction.end;
				continue;
			}
		}
		i += 1;
	}
	return result + text.slice(lastEmit);
}

function quoteStateBeforeOnLine(text: string, lineStart: number, end: number): string | null {
	let quote: string | null = null;
	let escaped = false;
	for (let index = lineStart; index < end; index += 1) {
		const ch = text[index];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === '\\' && quote !== "'") {
			escaped = true;
			continue;
		}
		if (quote) {
			if (ch === quote) quote = null;
			continue;
		}
		if (ch === '"' || ch === "'" || ch === '`') quote = ch;
	}
	return quote;
}

function findLineQuoteEnd(text: string, openIndex: number, quote: string, lineEnd: number): number {
	for (let index = openIndex + 1; index < lineEnd; index += 1) {
		const ch = text[index];
		if (ch === '\\' && quote !== "'") {
			index += 1;
			continue;
		}
		if (ch === quote) return index;
	}
	return -1;
}

function bearerBasicProsePhrase(text: string, contentStart: number, lineEnd: number): string {
	let phraseEnd = lineEnd;
	for (let pos = contentStart; pos < lineEnd; pos += 1) {
		const ch = text[pos];
		if (ch !== ' ' && ch !== '\t') continue;
		let next = pos + 1;
		while (next < lineEnd && (text[next] === ' ' || text[next] === '\t')) next += 1;
		if (next < lineEnd && looksLikeSiblingAssignmentAt(text, next)) {
			phraseEnd = pos;
			break;
		}
	}
	return text.slice(contentStart, phraseEnd).trim();
}

const bearerBasicDiagnosticNouns = new Set([
	'sanity',
	'network',
	'system',
	'input',
	'output',
	'file',
	'files',
	'overview',
	'settings',
	'instructions',
	'instruction',
	'analysis',
	'diagnostics',
	'diagnostic',
	'auth',
	'security',
	'permission',
	'permissions',
	'certificate',
	'certificates',
	'check',
	'checks',
	'authentication',
	'connectivity',
	'connection',
	'token',
	'tokens',
	'info',
	'information',
	'details',
	'detail',
	'setup',
	'configuration',
	'config',
	'validation',
	'verification',
	'health',
	'status',
	'operation',
	'request',
	'response',
	'handshake',
	'flow',
	'access',
	'header',
	'headers',
	'scheme',
	'format',
	'syntax',
	'usage',
	'help',
	'documentation',
	'docs',
	'service',
	'services',
	'support',
	'mode',
	'component',
	'components',
	'module',
	'modules',
	'subsystem',
	'layer',
	'integration',
	'pipeline',
	'workflow',
	'process',
	'path',
	'endpoint',
	'database',
	'storage',
	'memory',
	'disk',
	'cpu',
	'gpu',
	'host',
	'node',
	'cluster',
	'container',
	'image',
	'vm',
	'volume',
	'device',
	'driver',
	'kernel',
	'runtime',
	'environment',
	'deployment',
	'preflight',
	'policy',
	'policies',
	'target',
	'targets',
	'source',
	'sources',
	'destination',
	'client',
	'server',
	'proxy',
	'gateway',
	'route',
	'routes',
	'metric',
	'metrics',
	'trace',
	'log',
	'logs',
	'event',
	'events',
	'job',
	'jobs',
	'task',
	'tasks',
	'resource',
	'resources',
	'template',
	'templates',
	'manifest',
	'manifests',
	'payload',
	'schema',
	'protocol',
	'version',
	'compatibility',
	'migration',
	'startup',
	'shutdown',
	'recovery',
	'monitoring',
	'alerting',
	'audit'
]);

function isBearerBasicDiagnosticProse(text: string, contentStart: number, lineEnd: number): boolean {
	const phrase = bearerBasicProsePhrase(text, contentStart, lineEnd);
	if (!phrase) return false;
	const words = phrase.split(/\s+/);
	let diagnosticNouns = 0;
	for (const rawWord of words) {
		if (!/^[A-Za-z][A-Za-z']*[.!?]?$/.test(rawWord)) return false;
		const normalized = rawWord.replace(/[.!?]+$/, '').toLowerCase();
		const isStatusWord = environmentBuiltinProseWords.has(normalized);
		const isDiagnosticNoun = bearerBasicDiagnosticNouns.has(normalized);
		if (!isStatusWord && !isDiagnosticNoun) return false;
		if (isDiagnosticNoun) diagnosticNouns += 1;
	}
	return diagnosticNouns > 0;
}

/**
 * Redact Bearer/Basic scheme credentials with optional whitespace/`:`/`=`
 * separators, including newlines between the scheme/separator and the
 * credential value. Trailing credential tokens are consumed until a clear
 * diagnostic assignment boundary (for example `status=ok`), a structural
 * quote/closer, or end-of-line. Plain ordinary diagnostic prose carrying a
 * status/error word (e.g. `Basic authentication failed`) is preserved.
 */
function redactBearerBasicCredentials(text: string): string {
	const schemePattern = /\b(Bearer|Basic)\b/gi;
	let result = '';
	let lastIndex = 0;
	let match: RegExpExecArray | null;
	while ((match = schemePattern.exec(text)) !== null) {
		const matchStart = match.index;
		const schemeEnd = matchStart + match[0].length;
		let pos = schemeEnd;
		let sawWhitespace = false;
		let sawNewline = false;
		while (pos < text.length && /[ \t\r\n]/.test(text[pos])) {
			if (text[pos] === '\n' || text[pos] === '\r') sawNewline = true;
			pos += 1;
			sawWhitespace = true;
		}
		let explicitSeparator = false;
		if (text[pos] === ':' || text[pos] === '=') {
			explicitSeparator = true;
			pos += 1;
			while (pos < text.length && /[ \t\r\n]/.test(text[pos])) pos += 1;
		} else if (!sawWhitespace) {
			continue;
		}
		if (pos >= text.length) continue;
		const contentStart = pos;
		const lineStart = text.lastIndexOf('\n', matchStart) + 1;
		let lineEnd = text.indexOf('\n', contentStart);
		if (lineEnd === -1) lineEnd = text.length;
		if (
			!explicitSeparator &&
			!sawNewline &&
			isBearerBasicDiagnosticProse(text, contentStart, lineEnd)
		) {
			continue;
		}
		const enclosingQuote = quoteStateBeforeOnLine(text, lineStart, matchStart);
		let cursor = contentStart;
		while (cursor < lineEnd) {
			const ch = text[cursor];
			if (enclosingQuote && ch === enclosingQuote) break;
			if (!enclosingQuote) {
				if (ch === '"' || ch === "'" || ch === '`') {
					const closeIndex = findLineQuoteEnd(text, cursor, ch, lineEnd);
					if (closeIndex !== -1) {
						cursor = closeIndex + 1;
						continue;
					}
					cursor = lineEnd;
					break;
				}
				if (ch === ')' || ch === ']' || ch === '}') break;
			}
			if (
				cursor > contentStart &&
				(ch === ' ' || ch === '\t' || ch === ',' || ch === ';' || ch === '&')
			) {
				let next = cursor + 1;
				while (next < lineEnd && (text[next] === ' ' || text[next] === '\t')) next += 1;
				if (next < lineEnd && looksLikeSiblingAssignmentAt(text, next)) break;
				if (
					ch !== ' ' &&
					ch !== '\t' &&
					next < lineEnd &&
					(text[next] === '"' || text[next] === "'" || text[next] === '{' || text[next] === '[')
				) {
					break;
				}
			}
			cursor += 1;
		}
		const end = cursor;
		if (end <= contentStart) continue;
		result += text.slice(lastIndex, matchStart) + match[0] + ' [redacted]';
		lastIndex = end;
		schemePattern.lastIndex = end;
	}
	return result + text.slice(lastIndex);
}

/**
 * Deterministic redaction boundary for journaled diagnostics rendered by the
 * WebUI as selectable, copyable text (never executed):
 *
 * - Credentials and secret material are redacted wherever recognized.
 * - Raw shell environment/function dumps, dangerous shell syntax in
 *   environment/assignment values, and multiline credential blocks fail
 *   closed as a whole field where their grammar cannot be safely reduced.
 *
 * Arbitrary single-line shell-command-vs-prose text is intentionally NOT
 * classified: `echo ...`, `env -- echo ...`, `cat ...`, wrappers, relative
 * paths, slash prose, assignment command tails, and JSON with command-like
 * keys are preserved as text unless they independently match a credential or
 * raw environment dump rule.
 */

const envBlockJsonKeys = new Set([
	'environment_variables',
	'environment',
	'env_vars',
	'env'
]);

// Bound recursive decoding of JSON-encoded strings (double/triple-encoded
// payloads, etc.) so nested secrets are followed through several layers
// without allowing unbounded recursion.
const MAX_SANITIZATION_DEPTH = 16;

// Bound recursive JSON structural rewriting well below the JS call-stack
// limit. Deeply nested valid JSON fails closed to a safe JSON string marker
// instead of recursing until RangeError.
const MAX_JSON_REWRITE_DEPTH = 64;

function exceedsJsonNestingDepth(
	text: string,
	start: number,
	maxDepth: number,
	end = text.length
): boolean {
	let depth = 0;
	let inString = false;
	let escaped = false;
	for (let i = start; i < end && i < text.length; i += 1) {
		const ch = text[i];
		if (inString) {
			if (escaped) {
				escaped = false;
				continue;
			}
			if (ch === '\\') {
				escaped = true;
				continue;
			}
			if (ch === '"') inString = false;
			continue;
		}
		if (ch === '"') {
			inString = true;
			continue;
		}
		if (ch === '{' || ch === '[') {
			depth += 1;
			if (depth > maxDepth) return true;
		} else if (ch === '}' || ch === ']') {
			if (depth > 0) depth -= 1;
		}
	}
	return false;
}

const jsonEnvironmentMarkerKeys = new Set([
	'PATH',
	'HOME',
	'USER',
	'SHELL',
	'PWD',
	'LANG',
	'TERM',
	'HOSTNAME',
	'LD_LIBRARY_PATH'
]);

function jsonObjectIsRecognizedEnvironmentObject(
	text: string,
	pos: number,
	end: number
): boolean {
	if (text[pos] !== '{') return false;
	let i = skipJsonWhitespace(text, pos + 1);
	if (text[i] === '}') return false;
	let hasRecognizedEnvKey = false;
	let hasMarkerKey = false;
	let allKeysEnvStyle = true;
	while (i < end) {
		i = skipJsonWhitespace(text, i);
		if (text[i] === '}') return hasRecognizedEnvKey && (allKeysEnvStyle || hasMarkerKey);
		if (text[i] !== '"') return false;
		const keyToken = readJsonStringToken(text, i);
		if (keyToken.end > end) return false;
		const key = keyToken.value;
		const isUpperEnvStyle = /^[A-Z][A-Z0-9_]*$/.test(key);
		if (!isUpperEnvStyle) allKeysEnvStyle = false;
		if (
			isUpperEnvStyle &&
			(jsonEnvironmentMarkerKeys.has(key) || knownUpperEnvKeys.has(key) || isEnvKeyName(key))
		) {
			hasRecognizedEnvKey = true;
			hasMarkerKey = true;
		}
		i = skipJsonWhitespace(text, keyToken.end);
		if (text[i] !== ':') return false;
		i = skipJsonWhitespace(text, i + 1);
		const valueStart = i;
		const valueEnd = findJsonRawValueEnd(text, i);
		if (valueEnd <= valueStart || valueEnd > end) return false;
		i = skipJsonWhitespace(text, valueEnd);
		if (text[i] === ',') {
			i += 1;
			continue;
		}
		if (text[i] === '}') return hasRecognizedEnvKey && (allKeysEnvStyle || hasMarkerKey);
		return false;
	}
	return false;
}

interface ProtectedInlineJsonResult {
	text: string;
	restore: (value: string) => string;
}

const unlabelledJsonEnvironmentFragmentPattern =
	/^\{[^{}]*(?:["'](?:PATH|HOME|USER|SHELL|PWD|LANG|TERM|HOSTNAME|LD_LIBRARY_PATH)["']\s*:)[^{}]*(?:\{[^{}]*\}[^{}]*)*\}$/;

const structuredEnvLabelBeforeFragmentPattern =
	/(?:^|[^A-Za-z0-9_.-])(["']?)(?:environment_variables|environment|env_vars|env)\1(?![A-Za-z0-9_.-])[ \t]*[:=][ \t]*$/i;

function hasStructuredEnvLabelBeforeFragment(text: string, start: number): boolean {
	return structuredEnvLabelBeforeFragmentPattern.test(text.slice(0, start));
}

function hasSensitiveAssignmentBeforeFragment(text: string, start: number): boolean {
	const prefix = text.slice(0, start);
	const match =
		/(?:^|[\s,;(&])(?:--)?(["']?)([A-Za-z0-9_.-]+)\1[ \t]*[:=][ \t]*$/.exec(prefix);
	return match !== null && isSensitiveDiagnosticKey(match[2]);
}

function protectInlineJsonFragments(text: string, depth: number): ProtectedInlineJsonResult {
	const fragments: string[] = [];
	const placeholders: string[] = [];
	let placeholderPrefix = '__CHV_INLINE_JSON_FRAGMENT_';
	while (text.includes(placeholderPrefix)) placeholderPrefix += '_';
	let result = '';
	let last = 0;
	let i = 0;
	while (i < text.length) {
		const ch = text[i];
		if (ch !== '{' && ch !== '[') {
			i += 1;
			continue;
		}
		const close = findMatchingStructuredClose(text, i);
		if (close === -1) {
			i += 1;
			continue;
		}
		const fragmentEnd = close + 1;
		const candidate = text.slice(i, fragmentEnd);
		let sanitizedFragment: string;
		if (exceedsJsonNestingDepth(text, i, MAX_JSON_REWRITE_DEPTH, fragmentEnd)) {
			sanitizedFragment = JSON.stringify(redactedEnvironmentDump);
		} else {
			let parsed: unknown;
			try {
				parsed = JSON.parse(candidate);
			} catch {
				i += 1;
				continue;
			}
			if (parsed === null || typeof parsed !== 'object') {
				i += 1;
				continue;
			}
			const isRawEnvironmentMap =
				ch === '{' && jsonObjectIsRecognizedEnvironmentObject(text, i, fragmentEnd);
			if (hasStructuredEnvLabelBeforeFragment(text, i) || isRawEnvironmentMap) {
				sanitizedFragment = '[redacted environment]';
			} else if (hasSensitiveAssignmentBeforeFragment(text, i)) {
				// Keep credential-valued containers in the text pipeline so
				// relaxed auth/pass and assignment redactors can preserve valid
				// nested structures (for example `auth = {"mode":"oauth",...}`).
				i = fragmentEnd;
				continue;
			} else {
				const rewritten = rewriteJsonNormalValue(text, i, depth, 0);
				const rewrittenOutput = rewritten.changed ? rewritten.output : candidate;
				sanitizedFragment = unlabelledJsonEnvironmentFragmentPattern.test(rewrittenOutput)
					? '[redacted environment]'
					: rewrittenOutput;
			}
		}
		// Bracket-shaped placeholders remain transparent to key-assignment
		// parsers that expect optional `[...]` index suffixes (for example
		// `password[0]=secret`) while still protecting the JSON span itself.
		const placeholder = `[${placeholderPrefix}${fragments.length}__]`;
		fragments.push(sanitizedFragment);
		placeholders.push(placeholder);
		result += text.slice(last, i) + placeholder;
		last = fragmentEnd;
		i = fragmentEnd;
	}
	result += text.slice(last);
	const restore = (value: string): string => {
		let restored = value;
		for (let index = 0; index < placeholders.length; index += 1) {
			restored = restored.split(placeholders[index]).join(fragments[index]);
		}
		return restored;
	};
	return { text: result, restore };
}

function sanitizeDecodedJsonString(decoded: string, depth: number): string | null {
	const sanitized = sanitizeDiagnosticTextAtDepth(decoded, depth);
	if (sanitized === null || sanitized === decoded) return null;
	// The text sanitizer trims outer whitespace (and normalizes CRLF/NUL) for
	// display. If only that presentation normalization differed, keep the
	// original JSON string token untouched so benign values remain byte-for-byte.
	const benignNormalization = decoded.replace(/\u0000/g, '').replace(/\r\n/g, '\n').trim();
	if (sanitized === benignNormalization) return null;
	return sanitized;
}

function skipJsonWhitespace(text: string, pos: number): number {
	let i = pos;
	while (
		i < text.length &&
		(text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')
	) {
		i += 1;
	}
	return i;
}

function readJsonStringToken(
	text: string,
	pos: number
): { end: number; raw: string; value: string } {
	let i = pos + 1;
	while (i < text.length) {
		const ch = text[i];
		if (ch === '\\') {
			i += 2;
			continue;
		}
		if (ch === '"') {
			i += 1;
			break;
		}
		i += 1;
	}
	const raw = text.slice(pos, i);
	let value = '';
	try {
		const parsed = JSON.parse(raw);
		if (typeof parsed === 'string') value = parsed;
	} catch {
		value = raw.slice(1, -1);
	}
	return { end: i, raw, value };
}

function findJsonRawValueEnd(text: string, pos: number): number {
	if (pos >= text.length) return text.length;
	const first = text[pos];
	if (first === '"') return readJsonStringToken(text, pos).end;
	if (first === '{' || first === '[') {
		let depth = 0;
		let i = pos;
		while (i < text.length) {
			const ch = text[i];
			if (ch === '"') {
				i = readJsonStringToken(text, i).end;
				continue;
			}
			if (ch === '{' || ch === '[') depth += 1;
			else if (ch === '}' || ch === ']') {
				depth -= 1;
				if (depth === 0) return i + 1;
			}
			i += 1;
		}
		return text.length;
	}
	let i = pos;
	while (i < text.length) {
		const ch = text[i];
		if (
			ch === ' ' ||
			ch === '\t' ||
			ch === '\n' ||
			ch === '\r' ||
			ch === ',' ||
			ch === ']' ||
			ch === '}'
		) {
			break;
		}
		i += 1;
	}
	return i;
}

interface JsonRewriteResult {
	end: number;
	output: string;
	changed: boolean;
	failed?: boolean;
}

function decodedJsonStringEncodesEnvironmentContainer(value: string): boolean {
	let current = value;
	for (let layer = 0; layer <= MAX_SANITIZATION_DEPTH; layer += 1) {
		const trimmed = current.trim();
		if (!trimmed) return false;
		if (
			(trimmed.startsWith('{') || trimmed.startsWith('[')) &&
			exceedsJsonNestingDepth(trimmed, 0, MAX_JSON_REWRITE_DEPTH)
		) {
			return true;
		}
		let parsed: unknown;
		try {
			parsed = JSON.parse(trimmed);
		} catch {
			return false;
		}
		if (parsed !== null && typeof parsed === 'object') return true;
		if (typeof parsed !== 'string') return false;
		current = parsed;
	}
	// Extremely deep encoded string layers under an env key fail closed as an
	// environment container rather than risking a secret leak.
	return true;
}

function rewriteJsonRelaxedValue(
	text: string,
	pos: number,
	depth: number,
	nestingDepth = 0
): JsonRewriteResult {
	const end = findJsonRawValueEnd(text, pos);
	const raw = text.slice(pos, end);
	if (nestingDepth > MAX_JSON_REWRITE_DEPTH) {
		const replacement = JSON.stringify(redactedEnvironmentDump);
		return { end, output: replacement, changed: replacement !== raw };
	}
	const first = text[pos];
	if (first === '"') {
		const token = readJsonStringToken(text, pos);
		if (isSafeRelaxedCredentialContent(token.value)) {
			return { end, output: raw, changed: false };
		}
		const replacement = JSON.stringify('[redacted]');
		return { end, output: replacement, changed: replacement !== raw };
	}
	if (first === '{') {
		let output = '';
		let last = pos;
		let changed = false;
		let i = pos + 1;
		while (i < end) {
			i = skipJsonWhitespace(text, i);
			if (text[i] === '}') break;
			if (text[i] !== '"') return { end, output: '', changed: false, failed: true };
			const keyToken = readJsonStringToken(text, i);
			if (
				!isSensitiveDiagnosticKey(keyToken.value) &&
				!isSafeRelaxedContainerKey(keyToken.value)
			) {
				return { end, output: '', changed: false, failed: true };
			}
			i = skipJsonWhitespace(text, keyToken.end);
			if (text[i] !== ':') return { end, output: '', changed: false, failed: true };
			i = skipJsonWhitespace(text, i + 1);
			const valueStart = i;
			let member: JsonRewriteResult;
			if (
				isSensitiveDiagnosticKey(keyToken.value) &&
				!isRelaxedCredentialKey(keyToken.value)
			) {
				const valueEnd = findJsonRawValueEnd(text, valueStart);
				const replacement = JSON.stringify('[redacted]');
				member = {
					end: valueEnd,
					output: replacement,
					changed: replacement !== text.slice(valueStart, valueEnd)
				};
			} else {
				member = rewriteJsonRelaxedValue(text, valueStart, depth, nestingDepth + 1);
				if (member.failed) return { end, output: '', changed: false, failed: true };
			}
			if (member.changed) {
				output += text.slice(last, valueStart) + member.output;
				last = member.end;
				changed = true;
			}
			i = skipJsonWhitespace(text, member.end);
			if (text[i] === ',') {
				i += 1;
				continue;
			}
			if (text[i] === '}') break;
			return { end, output: '', changed: false, failed: true };
		}
		if (!changed) return { end, output: raw, changed: false };
		output += text.slice(last, end);
		return { end, output, changed: true };
	}
	if (first === '[') {
		let output = '';
		let last = pos;
		let changed = false;
		let i = pos + 1;
		while (i < end) {
			i = skipJsonWhitespace(text, i);
			if (text[i] === ']') break;
			const valueStart = i;
			const member = rewriteJsonRelaxedValue(text, valueStart, depth, nestingDepth + 1);
			if (member.failed) return { end, output: '', changed: false, failed: true };
			if (member.changed) {
				output += text.slice(last, valueStart) + member.output;
				last = member.end;
				changed = true;
			}
			i = skipJsonWhitespace(text, member.end);
			if (text[i] === ',') {
				i += 1;
				continue;
			}
			if (text[i] === ']') break;
			return { end, output: '', changed: false, failed: true };
		}
		if (!changed) return { end, output: raw, changed: false };
		output += text.slice(last, end);
		return { end, output, changed: true };
	}
	if (isSafeRelaxedCredentialContent(raw)) {
		return { end, output: raw, changed: false };
	}
	const replacement = JSON.stringify('[redacted]');
	return { end, output: replacement, changed: replacement !== raw };
}

function rewriteJsonNormalValue(
	text: string,
	pos: number,
	depth: number,
	nestingDepth = 0
): JsonRewriteResult {
	const end = findJsonRawValueEnd(text, pos);
	const raw = text.slice(pos, end);
	if (nestingDepth > MAX_JSON_REWRITE_DEPTH) {
		const replacement = JSON.stringify(redactedEnvironmentDump);
		return { end, output: replacement, changed: replacement !== raw };
	}
	const first = text[pos];
	if (first === '"') {
		const token = readJsonStringToken(text, pos);
		if (depth >= MAX_SANITIZATION_DEPTH) {
			// Beyond the recursion budget, fail closed rather than returning a
			// deeply nested payload that could still carry secrets.
			const replacement = JSON.stringify('[redacted]');
			return { end, output: replacement, changed: replacement !== raw };
		}
		const sanitized = sanitizeDecodedJsonString(token.value, depth + 1);
		if (sanitized === null) {
			return { end, output: raw, changed: false };
		}
		const replacement = JSON.stringify(sanitized);
		return { end, output: replacement, changed: replacement !== raw };
	}
	if (first === '{') {
		if (jsonObjectIsRecognizedEnvironmentObject(text, pos, end)) {
			const replacement = JSON.stringify('[redacted environment]');
			return { end, output: replacement, changed: replacement !== raw };
		}
		let output = '';
		let last = pos;
		let changed = false;
		let i = pos + 1;
		while (i < end) {
			i = skipJsonWhitespace(text, i);
			if (text[i] === '}') break;
			if (text[i] !== '"') break;
			const keyToken = readJsonStringToken(text, i);
			i = skipJsonWhitespace(text, keyToken.end);
			if (text[i] !== ':') break;
			i = skipJsonWhitespace(text, i + 1);
			const valueStart = i;
			const valueEnd = findJsonRawValueEnd(text, valueStart);
			const valueRaw = text.slice(valueStart, valueEnd);
			const lowerKey = keyToken.value.toLowerCase();
			let member: JsonRewriteResult;
			const envStringContainer =
				envBlockJsonKeys.has(lowerKey) &&
				valueRaw.startsWith('"') &&
				decodedJsonStringEncodesEnvironmentContainer(
					readJsonStringToken(text, valueStart).value
				);
			if (
				envBlockJsonKeys.has(lowerKey) &&
				(valueRaw.startsWith('{') || valueRaw.startsWith('[') || envStringContainer)
			) {
				const replacement = JSON.stringify('[redacted environment]');
				member = { end: valueEnd, output: replacement, changed: replacement !== valueRaw };
			} else if (isRelaxedCredentialKey(keyToken.value)) {
				const relaxed = rewriteJsonRelaxedValue(text, valueStart, depth, nestingDepth + 1);
				if (relaxed.failed) {
					const replacement = JSON.stringify('[redacted]');
					member = {
						end: valueEnd,
						output: replacement,
						changed: replacement !== valueRaw
					};
				} else {
					member = relaxed;
				}
			} else if (isSensitiveDiagnosticKey(keyToken.value)) {
				const replacement = JSON.stringify('[redacted]');
				member = { end: valueEnd, output: replacement, changed: replacement !== valueRaw };
			} else {
				member = rewriteJsonNormalValue(text, valueStart, depth, nestingDepth + 1);
			}
			if (member.changed) {
				output += text.slice(last, valueStart) + member.output;
				last = member.end;
				changed = true;
			}
			i = skipJsonWhitespace(text, member.end);
			if (text[i] === ',') {
				i += 1;
				continue;
			}
			if (text[i] === '}') break;
			break;
		}
		if (!changed) return { end, output: raw, changed: false };
		output += text.slice(last, end);
		return { end, output, changed: true };
	}
	if (first === '[') {
		let output = '';
		let last = pos;
		let changed = false;
		let i = pos + 1;
		while (i < end) {
			i = skipJsonWhitespace(text, i);
			if (text[i] === ']') break;
			const valueStart = i;
			const member = rewriteJsonNormalValue(text, valueStart, depth, nestingDepth + 1);
			if (member.changed) {
				output += text.slice(last, valueStart) + member.output;
				last = member.end;
				changed = true;
			}
			i = skipJsonWhitespace(text, member.end);
			if (text[i] === ',') {
				i += 1;
				continue;
			}
			if (text[i] === ']') break;
			break;
		}
		if (!changed) return { end, output: raw, changed: false };
		output += text.slice(last, end);
		return { end, output, changed: true };
	}
	return { end, output: raw, changed: false };
}

function redactJsonDocumentText(text: string, depth: number): string {
	const start = skipJsonWhitespace(text, 0);
	const result = rewriteJsonNormalValue(text, start, depth);
	return text.slice(0, start) + result.output + text.slice(result.end);
}

function sanitizeDiagnosticTextAtDepth(value: unknown, depth: number): string | null {
	if (typeof value !== 'string') return null;
	// Preserve leading indentation during line-based YAML/env processing; the
	// final result is trimmed at the end like before.
	let text = value.replace(/\u0000/g, '').replace(/\r\n/g, '\n');
	if (!text.trim()) return null;

	// Raw shell environment/function dumps are redacted as a whole field:
	// shell grammar is too permissive to safely reduce every continuation
	// form. Single-line command-like prose is deliberately preserved here and
	// only independently matched credential/env rules below may redact it.
	if (isRawShellEnvironmentDump(text)) return redactedEnvironmentDump;

	const jsonStart = skipJsonWhitespace(text, 0);
	if (
		(text[jsonStart] === '{' || text[jsonStart] === '[') &&
		exceedsJsonNestingDepth(text, jsonStart, MAX_JSON_REWRITE_DEPTH)
	) {
		// Fail closed with valid JSON rather than recursing through an
		// adversarial nesting depth and overflowing the stack.
		return JSON.stringify(redactedEnvironmentDump);
	}

	// Whole-document JSON is parsed and rewritten in a formatting-preserving
	// way so redactions keep valid JSON (quoted replacement values, escaped
	// string contents, nested env/auth blocks). Inline JSON fragments in prose
	// go through the same recursive JSON-aware rewrite below.
	if (depth <= MAX_SANITIZATION_DEPTH && isValidJsonDocumentText(text)) {
		const jsonText = redactJsonDocumentText(text, depth);
		const trimmedJson = jsonText.trim();
		return trimmedJson.length > 0 ? trimmedJson : null;
	}

	const protectedInline = protectInlineJsonFragments(text, depth);
	text = protectedInline.text;

	// Secret blocks and inline authorization material.
	text = text.replace(
		/-----BEGIN [A-Z0-9 ]*(?:PRIVATE|SECRET) KEY(?: BLOCK)?-----[\s\S]*?(?:-----END [A-Z0-9 ]*(?:PRIVATE|SECRET) KEY(?: BLOCK)?-----|$)/gi,
		'[redacted private key]'
	);
	text = text.replace(/\bAGE-SECRET-KEY-1[0-9A-Z]+\b/g, '[redacted private key]');
	text = redactBearerBasicCredentials(text);
	text = text.replace(
		/\b([a-z][a-z0-9+.-]*:\/\/)[^\s/?#]*:[^\s/?#]*@/gi,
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
	if (trimmed.length === 0) return null;
	const restored = protectedInline.restore(trimmed);
	return restored.length > 0 ? restored : null;
}

export function sanitizeDiagnosticText(value: unknown): string | null {
	return sanitizeDiagnosticTextAtDepth(value, 0);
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
