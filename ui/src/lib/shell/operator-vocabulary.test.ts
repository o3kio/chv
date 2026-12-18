import { describe, expect, it } from 'vitest';

import { OPERATOR_VOCABULARY, searchSynonymKeys } from '#lib/shell/operator-vocabulary.ts';
import { buildSearchIndex, search } from '#lib/stores/search.svelte.ts';

describe('operator vocabulary', () => {
	it('maps familiar search synonyms to the canonical glossary term', () => {
		expect(searchSynonymKeys('vm')).toContain('instance');
		expect(searchSynonymKeys('node')).toContain('host');
		expect(searchSynonymKeys('server')).toContain('host');
		expect(searchSynonymKeys('cluster')).toContain('cloud');
	});

	it('does not describe volumes as a storage pool catalog', () => {
		expect(OPERATOR_VOCABULARY.volume.searchSynonyms).not.toContain('pool');
		expect(OPERATOR_VOCABULARY.volume.searchSynonyms).not.toContain('pools');
	});

	it('keeps existing API/URL identifiers stable', () => {
		expect(OPERATOR_VOCABULARY.host.apiIdentifiers).toEqual(expect.arrayContaining(['node', 'nodes']));
		expect(OPERATOR_VOCABULARY.instance.apiIdentifiers).toEqual(expect.arrayContaining(['vm', 'vms']));
		expect(OPERATOR_VOCABULARY.cloud.apiIdentifiers).toContain('cluster');
	});
});

describe('search vocabulary behavior', () => {
	it('finds Instances for a VM query and Hosts for a node query', () => {
		buildSearchIndex({});
		expect(search('vm')[0]?.item.name).toBe('Instances');
		expect(search('vm')[0]?.item.route).toBe('/vms');
		expect(search('node')[0]?.item.name).toBe('Hosts');
		expect(search('node')[0]?.item.route).toBe('/nodes');
		expect(search('storage')[0]?.item.name).toBe('Volumes');
		expect(search('storage')[0]?.item.route).toBe('/volumes');
	});
});
