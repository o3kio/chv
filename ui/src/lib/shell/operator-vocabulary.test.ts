import { describe, expect, it } from 'vitest';

import { OPERATOR_VOCABULARY, searchSynonymKeys } from '#lib/shell/operator-vocabulary.ts';
import { buildSearchIndex, search } from '#lib/stores/search.svelte.ts';

describe('operator vocabulary', () => {
	it('maps familiar search synonyms to the canonical glossary term', () => {
		expect(searchSynonymKeys('vm')).toContain('instance');
		expect(searchSynonymKeys('node')).toContain('host');
		expect(searchSynonymKeys('server')).toContain('host');
		expect(searchSynonymKeys('cluster')).toContain('cloud');
		expect(searchSynonymKeys('virtual machine')).toContain('instance');
		expect(searchSynonymKeys('block device')).toContain('volume');
	});

	it('matches whole glossary tokens only, never prose meaning copy', () => {
		expect(searchSynonymKeys('a')).toEqual([]);
		expect(searchSynonymKeys('st')).toEqual([]);
		expect(searchSynonymKeys('logical')).toEqual([]);
		expect(searchSynonymKeys('acknowledgment')).toEqual([]);
		expect(searchSynonymKeys('log')).toEqual(['event']);
		expect(searchSynonymKeys('incident')).toEqual(['alert']);
	});

	it('requires all tokens of a multi-word query to match one glossary term', () => {
		expect(searchSynonymKeys('virtual machine')).toEqual(['instance']);
		expect(searchSynonymKeys('block device')).toEqual(['volume']);
		expect(searchSynonymKeys('machine image')).toEqual([]);
		expect(searchSynonymKeys('virtual image')).toEqual([]);
	});

	it('does not describe volumes as a storage pool catalog', () => {
		expect(OPERATOR_VOCABULARY.volume.searchSynonyms).not.toContain('pool');
		expect(OPERATOR_VOCABULARY.volume.searchSynonyms).not.toContain('pools');
	});

	it('keeps events and alerts distinct in search synonyms', () => {
		expect(OPERATOR_VOCABULARY.event.searchSynonyms).not.toContain('incident');
		expect(OPERATOR_VOCABULARY.alert.searchSynonyms).toContain('incident');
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
		expect(search('cluster')[0]?.item.name).toBe('Clouds');
		expect(search('cluster')[0]?.item.route).toBe('/clusters');
		expect(search('storage')[0]?.item.name).toBe('Volumes');
		expect(search('storage')[0]?.item.route).toBe('/volumes');
	});

	it('does not expand short or partial queries into unrelated pages', () => {
		buildSearchIndex({});
		expect(search('a')).toEqual([]);
		expect(search('st')).toEqual([]);
	});

	it('keeps log on Events and incident on Alerts only', () => {
		buildSearchIndex({});
		expect(search('log').map((result) => result.item.name)).toEqual(['Events']);
		expect(search('incident').map((result) => result.item.name)).toEqual(['Alerts']);
	});

	it('keeps multi-word synonym searches scoped to the matching page', () => {
		buildSearchIndex({});
		expect(search('virtual machine').map((result) => result.item.name)).toEqual(['Instances']);
		expect(search('block device').map((result) => result.item.name)).toEqual(['Volumes']);
		expect(search('machine image')).toEqual([]);
	});

	it('indexes the Quotas page under Settings', () => {
		buildSearchIndex({});
		expect(search('quotas')[0]?.item.name).toBe('Quotas');
		expect(search('quotas')[0]?.item.route).toBe('/quotas');
	});
});
