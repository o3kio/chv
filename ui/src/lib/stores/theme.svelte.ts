export type Theme = 'light' | 'dark';

const STORAGE_KEY = 'chv-theme';

function canUseStorage(): boolean {
	return typeof localStorage !== 'undefined' && typeof localStorage.getItem === 'function';
}

function readStoredTheme(): Theme | null {
	if (!canUseStorage()) return null;
	const stored = localStorage.getItem(STORAGE_KEY);
	return stored === 'dark' || stored === 'light' ? stored : null;
}

export function resolveTheme(stored: string | null, prefersDark: boolean): Theme {
	if (stored === 'dark' || stored === 'light') return stored;
	return prefersDark ? 'dark' : 'light';
}

function systemPrefersDark(): boolean {
	return (
		typeof window !== 'undefined' &&
		typeof window.matchMedia === 'function' &&
		window.matchMedia('(prefers-color-scheme: dark)').matches
	);
}

function getInitialTheme(): Theme {
	return resolveTheme(readStoredTheme(), systemPrefersDark());
}

let current = $state<Theme>(getInitialTheme());
let boundMedia: MediaQueryList | null = null;

function applyTheme(): void {
	if (typeof document !== 'undefined') {
		document.documentElement.dataset.theme = current;
	}
}

function handleSystemPreferenceChange(event: MediaQueryListEvent): void {
	// An explicit user choice persists and must win over later OS changes.
	if (readStoredTheme()) return;
	current = event.matches ? 'dark' : 'light';
	applyTheme();
}

export const theme = {
	get value() {
		return current;
	},
	toggle() {
		current = current === 'light' ? 'dark' : 'light';
		if (canUseStorage()) localStorage.setItem(STORAGE_KEY, current);
		applyTheme();
	},
	init() {
		applyTheme();
		if (
			!readStoredTheme() &&
			typeof window !== 'undefined' &&
			typeof window.matchMedia === 'function'
		) {
			const query = window.matchMedia('(prefers-color-scheme: dark)');
			if (query !== boundMedia) {
				boundMedia?.removeEventListener?.('change', handleSystemPreferenceChange);
				query.addEventListener?.('change', handleSystemPreferenceChange);
				boundMedia = query;
			}
		}
	}
};
