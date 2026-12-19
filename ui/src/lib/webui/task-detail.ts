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
		/(^|[^A-Za-z0-9_.-])(["']?)(?:environment_variables|environment|env_vars|env)\2(?![A-Za-z0-9_.-])\s*[:=]\s*/gi;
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

// Explicit process-environment variable keys: uppercase env-style names plus
// the lowercase proxy/path variables that commonly leak in diagnostics.
const upperEnvKey = /^[A-Z][A-Z0-9_]*$/;
const lowerEnvKey =
	/^(?:(?:.*_)?(?:proxy|path)|home|user|username|shell|pwd|lang|term|hostname|tmpdir|ld_library_path)$/i;

function isEnvironmentAssignmentKey(key: string): boolean {
	return upperEnvKey.test(key) || lowerEnvKey.test(key);
}

const sensitiveKey =
	/(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential|cookie|authorization|session)/i;

function isSensitiveDiagnosticKey(key: string): boolean {
	return sensitiveKey.test(key);
}

interface SensitiveValueRedaction {
	end: number;
	replacement: string;
}

/**
 * Consume a sensitive assignment's value while preserving quotes and trailing
 * delimiters/punctuation (`password=(hunter2)` -> `password=([redacted])`).
 */
function redactSensitiveValue(text: string, valueStart: number): SensitiveValueRedaction | null {
	if (valueStart >= text.length) return null;
	const first = text[valueStart];

	if (first === '"' || first === "'") {
		const quote = first;
		let i = valueStart + 1;
		let escaped = false;
		while (i < text.length) {
			const ch = text[i];
			if (escaped) {
				escaped = false;
				i += 1;
				continue;
			}
			if (ch === '\\' && quote !== "'") {
				escaped = true;
				i += 1;
				continue;
			}
			if (ch === quote) {
				if (quote === "'" && text[i + 1] === "'") {
					i += 2;
					continue;
				}
				return { end: i + 1, replacement: `${quote}[redacted]${quote}` };
			}
			if (ch === '\n') break;
			i += 1;
		}
		return { end: i, replacement: `${quote}[redacted]${quote}` };
	}

	if (first === '{' || first === '[') {
		const closeIndex = findMatchingStructuredClose(text, valueStart);
		if (closeIndex !== -1) {
			return { end: closeIndex + 1, replacement: '[redacted]' };
		}
	}

	let i = valueStart;
	while (i < text.length) {
		const ch = text[i];
		if (/\s/.test(ch) || ch === ',' || ch === ';' || ch === ')' || ch === ']' || ch === '}') {
			break;
		}
		i += 1;
	}
	if (i === valueStart) return null;
	const token = text.slice(valueStart, i);
	// Preserve leading opening delimiters such as `(` in `password=(hunter2)`.
	const leading = token.match(/^[([{]+/)?.[0] ?? '';
	return { end: i, replacement: `${leading}[redacted]` };
}

function redactCliFlagSecrets(text: string): string {
	const pattern =
		/(^|\s)(--?(?:password|passwd|secret|token|api[-_]?key|authorization))(?:=|\s+)/gi;
	let result = '';
	let cursor = 0;
	let match: RegExpExecArray | null;
	while ((match = pattern.exec(text)) !== null) {
		const valueStart = match.index + match[0].length;
		const redaction = redactSensitiveValue(text, valueStart);
		if (!redaction) continue;
		result += text.slice(cursor, valueStart) + redaction.replacement;
		cursor = redaction.end;
		pattern.lastIndex = redaction.end;
	}
	return result + text.slice(cursor);
}

/**
 * Redact sensitive key/value assignments at any nesting depth in JSON/object/
 * list payloads without consuming opening `{`/`[` as a scalar value (which
 * would skip credentials nested under non-sensitive outer keys).
 */
function redactKeyValueSecrets(text: string): string {
	const pattern =
		/(^|[^A-Za-z0-9_.-])(["']?)([A-Za-z0-9_.-]+)\2(\s*[:=]\s*)/g;
	let result = '';
	let cursor = 0;
	let searchIndex = 0;
	let match: RegExpExecArray | null;
	while (true) {
		pattern.lastIndex = searchIndex;
		match = pattern.exec(text);
		if (!match) break;
		const key = match[3];
		const valueStart = match.index + match[0].length;
		// CLI flags (`--password=...`, `--token=...`) are handled by
		// redactCliFlagSecrets so values are not redacted twice.
		if (key.startsWith('-') || !isSensitiveDiagnosticKey(key)) {
			// Continue scanning inside non-sensitive structured values so nested
			// credential keys are still found.
			searchIndex = valueStart;
			continue;
		}
		const redaction = redactSensitiveValue(text, valueStart);
		if (!redaction) {
			searchIndex = valueStart;
			continue;
		}
		result += text.slice(cursor, valueStart) + redaction.replacement;
		cursor = redaction.end;
		searchIndex = redaction.end;
	}
	return result + text.slice(cursor);
}

/**
 * Redact credential-like values and raw environment dumps from a journaled
 * diagnostic while preserving all non-sensitive message text (including line
 * breaks and length) so the rest of the message remains complete and copyable.
 */
export function sanitizeDiagnosticText(value: unknown): string | null {
	if (typeof value !== 'string') return null;
	let text = value.replace(/\u0000/g, '').replace(/\r\n/g, '\n').trim();
	if (!text) return null;

	// Secret blocks and inline authorization material.
	text = text.replace(
		/-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/gi,
		'[redacted private key]'
	);
	text = text.replace(
		/\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+/gi,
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
	const bulletAssignment = /^\s*[-*]\s+(["']?)([A-Za-z_][A-Za-z0-9_]*)\1\s*[:=]/;
	const plainAssignment = /^\s*(["']?)([A-Za-z_][A-Za-z0-9_]*)\1\s*[:=]/;
	const yamlSequenceLine = /^\s*[-*](?:\s|$)/;
	const lines = text.split('\n');
	const sanitizedLines: string[] = [];
	let envBlockIndent: number | null = null;

	for (const line of lines) {
		const indent = line.match(/^(\s*)/)?.[1].length ?? 0;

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

		// Raw environment-dump lines only: explicit env prefixes, exports, or
		// assignments whose key is an env-style/proxy/path variable (using `=`
		// or YAML `:`). Ordinary diagnostic `code=... status=... retry=...` and
		// `code: ... status: ... retry: ...` lines pass through.
		const bulletKey = line.match(bulletAssignment)?.[2];
		const plainKey = line.match(plainAssignment)?.[2];
		const isEnvDumpLine =
			envPrefixedAssignment.test(line) ||
			exportAssignment.test(line) ||
			(bulletKey !== undefined && isEnvironmentAssignmentKey(bulletKey)) ||
			(plainKey !== undefined && isEnvironmentAssignmentKey(plainKey));
		if (isEnvDumpLine) {
			sanitizedLines.push('[redacted environment entry]');
			continue;
		}

		sanitizedLines.push(line);
	}
	text = sanitizedLines.join('\n');
	text = redactCliFlagSecrets(text);
	text = redactKeyValueSecrets(text);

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
