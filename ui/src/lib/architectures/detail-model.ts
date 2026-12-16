import type { Architecture } from '#lib/bff/architectures.ts';

/**
 * Loader payload for the architecture detail route.
 *
 * Kept in a plain module so the page, its runes-based controller, and the
 * extracted view components can share the type without importing route files.
 */
export type ArchitectureDetailModel =
	| {
			state: 'ready';
			architecture: Architecture;
			designGraphJson: string | null;
			latestYaml: string | null;
	  }
	| { state: 'error'; id: string; errorMessage: string };
