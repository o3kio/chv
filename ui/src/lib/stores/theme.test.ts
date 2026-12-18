import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resolveTheme } from './theme.svelte.ts';

interface MatchMediaStub {
	matches: boolean;
	listeners: Set<(event: MediaQueryListEvent) => void>;
	mql: MediaQueryList;
	setMatches(value: boolean): void;
}

function installMatchMedia(initialMatches: boolean): MatchMediaStub {
	const stub: MatchMediaStub = {
		matches: initialMatches,
		listeners: new Set(),
		setMatches(value: boolean) {
			stub.matches = value;
			for (const listener of stub.listeners) {
				listener({ matches: value } as MediaQueryListEvent);
			}
		},
		mql: undefined as unknown as MediaQueryList
	};

	const mql = {
		get matches() {
			return stub.matches;
		},
		media: '(prefers-color-scheme: dark)',
		addEventListener: vi.fn((type: string, listener: (event: MediaQueryListEvent) => void) => {
			if (type === 'change') stub.listeners.add(listener);
		}),
		removeEventListener: vi.fn((type: string, listener: (event: MediaQueryListEvent) => void) => {
			if (type === 'change') stub.listeners.delete(listener);
		})
	} as unknown as MediaQueryList;
	stub.mql = mql;

	Object.defineProperty(window, 'matchMedia', {
		configurable: true,
		writable: true,
		value: vi.fn(() => mql)
	});

	return stub;
}

function clearThemeState() {
	localStorage.clear();
	delete document.documentElement.dataset.theme;
}

async function loadThemeModule() {
	vi.resetModules();
	return await import('./theme.svelte.ts');
}

describe('resolveTheme', () => {
	it('prefers an explicit stored theme over the system preference', () => {
		expect(resolveTheme('light', true)).toBe('light');
		expect(resolveTheme('dark', false)).toBe('dark');
	});

	it('falls back to the system preference when no valid theme is stored', () => {
		expect(resolveTheme(null, true)).toBe('dark');
		expect(resolveTheme(null, false)).toBe('light');
		expect(resolveTheme('invalid', true)).toBe('dark');
	});
});

describe('theme store', () => {
	beforeEach(() => {
		clearThemeState();
	});

	afterEach(() => {
		vi.restoreAllMocks();
		clearThemeState();
	});

	it('follows the system preference when no choice has been persisted', async () => {
		const media = installMatchMedia(true);
		const { theme } = await loadThemeModule();

		expect(theme.value).toBe('dark');
		theme.init();
		expect(document.documentElement.dataset.theme).toBe('dark');

		media.setMatches(false);
		expect(theme.value).toBe('light');
		expect(document.documentElement.dataset.theme).toBe('light');
	});

	it('restores an explicitly persisted theme over the system preference', async () => {
		localStorage.setItem('chv-theme', 'dark');
		const media = installMatchMedia(false);
		const { theme } = await loadThemeModule();

		expect(theme.value).toBe('dark');
		theme.init();
		expect(document.documentElement.dataset.theme).toBe('dark');

		// Once a user has chosen a theme, later OS changes must not override it.
		media.setMatches(true);
		expect(theme.value).toBe('dark');
		expect(document.documentElement.dataset.theme).toBe('dark');
	});

	it('persists toggles and keeps the chosen theme after a reload', async () => {
		installMatchMedia(false);
		const first = await loadThemeModule();
		first.theme.init();
		expect(first.theme.value).toBe('light');

		first.theme.toggle();
		expect(first.theme.value).toBe('dark');
		expect(localStorage.getItem('chv-theme')).toBe('dark');
		expect(document.documentElement.dataset.theme).toBe('dark');

		// Simulate a reload where the OS now prefers light: stored dark wins.
		installMatchMedia(false);
		const second = await loadThemeModule();
		second.theme.init();
		expect(second.theme.value).toBe('dark');
		expect(document.documentElement.dataset.theme).toBe('dark');

		second.theme.toggle();
		expect(second.theme.value).toBe('light');
		expect(localStorage.getItem('chv-theme')).toBe('light');
		expect(document.documentElement.dataset.theme).toBe('light');
	});

	it('does not duplicate the system preference listener on repeated init', async () => {
		const media = installMatchMedia(false);
		const { theme } = await loadThemeModule();

		theme.init();
		theme.init();
		theme.init();

		expect(media.listeners.size).toBe(1);
	});
});
