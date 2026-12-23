import { describe, expect, it } from 'vitest';
import {
	MAX_DERIVED_ATTACHMENT_SUFFIX,
	NETWORK_ATTACHMENT_DISABLED_REASON,
	buildAttachNicPayload,
	derivedAttachmentIdCandidate,
	buildDetachNicPayload,
	buildReplaceNicPayload,
	isDesiredPowerStateStoppedForNetworkAttachment,
	isObservedPowerStateStoppedForNetworkAttachment,
	networkAttachmentEditability,
	nextAttachmentId,
	normalizeNetworkOptions,
	validateMacAddress
} from './vm-network.ts';

describe('vm-network helpers', () => {
	it('mirrors CP/BFF stopped-state admission for desired and observed predicates', () => {
		// Desired admits only exact trimmed Stopped/Created.
		for (const desired of ['Stopped', 'Created', ' Stopped ', '\tCreated\n']) {
			expect(isDesiredPowerStateStoppedForNetworkAttachment(desired)).toBe(true);
		}
		for (const desired of [
			'Shutdown',
			'stopped',
			'created',
			'Stopped VM',
			'Running',
			'Failed',
			'Pending',
			'',
			'   ',
			null,
			undefined
		]) {
			expect(isDesiredPowerStateStoppedForNetworkAttachment(desired)).toBe(false);
		}

		// Observed admits exact trimmed Stopped/Created/Shutdown; explicit
		// observed power overrides runtime_status unless it is empty/unknown.
		for (const observed of ['Stopped', 'Created', 'Shutdown', ' Shutdown ']) {
			expect(isObservedPowerStateStoppedForNetworkAttachment(observed, 'Running')).toBe(true);
		}
		for (const observed of ['stopped', 'shutdown', 'Running', 'Paused', 'Failed']) {
			expect(isObservedPowerStateStoppedForNetworkAttachment(observed, 'Stopped')).toBe(false);
		}
		expect(isObservedPowerStateStoppedForNetworkAttachment(null, 'Stopped')).toBe(true);
		expect(isObservedPowerStateStoppedForNetworkAttachment('', 'Created')).toBe(true);
		expect(isObservedPowerStateStoppedForNetworkAttachment('   ', 'Shutdown')).toBe(true);
		// Explicit case-insensitive unknown is absent, matching BFF/CP fallback.
		expect(isObservedPowerStateStoppedForNetworkAttachment('unknown', 'Stopped')).toBe(true);
		expect(isObservedPowerStateStoppedForNetworkAttachment(' UnKnOwN ', 'Created')).toBe(true);
		expect(isObservedPowerStateStoppedForNetworkAttachment('unknown', 'Running')).toBe(false);
		// Authority Failed/Pending always wins over explicit observed power.
		expect(isObservedPowerStateStoppedForNetworkAttachment('Stopped', 'Failed')).toBe(false);
		expect(isObservedPowerStateStoppedForNetworkAttachment('Shutdown', 'Pending')).toBe(false);
		expect(isObservedPowerStateStoppedForNetworkAttachment('Stopped', ' Failed ')).toBe(false);
		expect(isObservedPowerStateStoppedForNetworkAttachment(null, 'Running')).toBe(false);
		expect(isObservedPowerStateStoppedForNetworkAttachment(undefined, undefined)).toBe(false);

		// Full editability predicate matches CP/BFF:
		// desired Stopped/Created AND observed Stopped/Created/Shutdown.
		for (const summary of [
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'Stopped' },
			{ desired_power_state: 'Created', explicit_observed_power_state: 'Shutdown' },
			{ desired_power_state: ' Stopped ', runtime_status: 'Created' },
			{ desired_power_state: 'Stopped', explicit_observed_power_state: '  ', runtime_status: 'Shutdown' },
			// Explicit unknown is absent, so runtime_status is the fallback.
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'unknown', runtime_status: 'Stopped' },
			{ desired_power_state: 'Created', explicit_observed_power_state: ' Unknown ', runtime_status: 'Shutdown' }
		]) {
			expect(networkAttachmentEditability(summary)).toEqual({ enabled: true, reason: null });
		}
		for (const summary of [
			// Desired Shutdown is disabled even when observed stopped.
			{ desired_power_state: 'Shutdown', explicit_observed_power_state: 'Shutdown' },
			{ desired_power_state: 'Running', explicit_observed_power_state: 'Stopped' },
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'Running' },
			// Authority Failed/Pending always disables actions.
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'Stopped', runtime_status: 'Failed' },
			{ desired_power_state: 'Created', explicit_observed_power_state: 'Shutdown', runtime_status: 'Pending' },
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'Stopped', runtime_status: ' Failed ' },
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'unknown', runtime_status: 'Running' },
			{ desired_power_state: 'Stopped', explicit_observed_power_state: null, runtime_status: 'Running' },
			{ desired_power_state: 'Stopped', explicit_observed_power_state: 'stopped' },
			{ desired_power_state: 'stopped', explicit_observed_power_state: 'Stopped' },
			{ desired_power_state: null, runtime_status: 'Stopped' },
			{ desired_power_state: 'Stopped', runtime_status: null }
		]) {
			expect(networkAttachmentEditability(summary)).toEqual({
				enabled: false,
				reason: NETWORK_ATTACHMENT_DISABLED_REASON
			});
		}
		expect(NETWORK_ATTACHMENT_DISABLED_REASON).toBe('stop the VM to change network attachments');
	});

	it('builds attach payload with optional lower-cased MAC and omits blank MAC', () => {
		expect(
			buildAttachNicPayload({
				vmId: 'vm-1',
				networkId: 'net-1',
				macAddress: '',
				attachmentId: 'nic-1'
			})
		).toEqual({
			ok: true,
			payload: { vm_id: 'vm-1', network_id: 'net-1', attachment_id: 'nic-1' }
		});
		expect(
			buildAttachNicPayload({
				vmId: 'vm-1',
				networkId: 'net-1',
				macAddress: '02:AA:00:00:00:01'
			})
		).toEqual({
			ok: true,
			payload: { vm_id: 'vm-1', network_id: 'net-1', mac_address: '02:aa:00:00:00:01' }
		});
		expect(buildAttachNicPayload({ vmId: 'vm-1', networkId: '', macAddress: '' })).toEqual({
			ok: false,
			error: 'Select a network.'
		});
		expect(validateMacAddress('not-a-mac').ok).toBe(false);
	});

	it('rejects attachment ids that BFF/Core safe-ID validation refuses', () => {
		for (const badId of [
			'nic:1',
			'nic/1',
			'nic\\1',
			'nic 1',
			'nic,1',
			'nic\t1',
			'nic\n1',
			'nic\u00001',
			'nic\u00e91',
			'..',
			'.',
			'nic..1',
			'a'.repeat(129)
		]) {
			const attach = buildAttachNicPayload({
				vmId: 'vm-1',
				networkId: 'net-1',
				macAddress: '',
				attachmentId: badId
			});
			expect(attach.ok, `attach should reject ${JSON.stringify(badId)}`).toBe(false);
			if (!attach.ok) {
				expect(attach.error).toContain('NIC id must be a safe ASCII identifier');
			}
			const replace = buildReplaceNicPayload({
				vmId: 'vm-1',
				attachmentId: badId,
				networkId: 'net-1',
				macAddress: ''
			});
			expect(replace.ok, `replace should reject ${JSON.stringify(badId)}`).toBe(false);
			if (!replace.ok) {
				expect(replace.error).toContain('NIC id must be a safe ASCII identifier');
			}
		}
		expect(
			buildAttachNicPayload({
				vmId: 'vm-1',
				networkId: 'net-1',
				macAddress: '',
				attachmentId: 'nic-1.a_b'
			})
		).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				network_id: 'net-1',
				attachment_id: 'nic-1.a_b'
			}
		});
		const maxLengthId = 'a'.repeat(128);
		expect(
			buildAttachNicPayload({
				vmId: 'vm-1',
				networkId: 'net-1',
				macAddress: '',
				attachmentId: maxLengthId
			})
		).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				network_id: 'net-1',
				attachment_id: maxLengthId
			}
		});
		expect(
			buildAttachNicPayload({
				vmId: 'vm:1',
				networkId: 'net-1',
				macAddress: ''
			})
		).toEqual({
			ok: false,
			error:
				"Instance id must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')."
		});
		expect(
			buildReplaceNicPayload({
				vmId: 'vm-1',
				attachmentId: 'nic-1',
				networkId: 'net:1',
				macAddress: ''
			})
		).toEqual({
			ok: false,
			error:
				"Network id must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')."
		});
	});

	it('builds a single replace payload and a detach payload', () => {
		expect(
			buildReplaceNicPayload({
				vmId: 'vm-1',
				attachmentId: 'nic-a',
				networkId: 'net-2',
				macAddress: ''
			})
		).toEqual({
			ok: true,
			payload: { vm_id: 'vm-1', attachment_id: 'nic-a', network_id: 'net-2' }
		});
		expect(
			buildReplaceNicPayload({
				vmId: 'vm-1',
				attachmentId: '',
				networkId: 'net-2',
				macAddress: ''
			})
		).toEqual({ ok: false, error: 'NIC id is required.' });
		expect(buildDetachNicPayload(' vm-1 ', ' nic-a ')).toEqual({
			vm_id: 'vm-1',
			attachment_id: 'nic-a'
		});
	});

	it('generates unique deterministic attachment ids for repeated attaches', () => {
		expect(nextAttachmentId('vm-1', 'net-2', [])).toBe('vm-1-net-2');
		expect(nextAttachmentId('vm-1', 'net-2', ['nic-a'])).toBe('vm-1-net-2');
		expect(nextAttachmentId('vm-1', 'net-2', ['vm-1-net-2'])).toBe('vm-1-net-2-2');
		expect(
			nextAttachmentId('vm-1', 'net-2', ['vm-1-net-2', 'vm-1-net-2-2'])
		).toBe('vm-1-net-2-3');
		expect(
			nextAttachmentId(' vm-1 ', ' net-2 ', ['vm-1-net-2'])
		).toBe('vm-1-net-2-2');
	});

	it('bounds derived-id probing and reports exhaustion clearly', () => {
		const base = 'vm-1-net-2';
		const dense = [
			base,
			'other-nic',
			...Array.from({ length: MAX_DERIVED_ATTACHMENT_SUFFIX - 1 }, (_, index) => `${base}-${index + 2}`)
		];
		expect(() => nextAttachmentId('vm-1', 'net-2', dense)).toThrow(
			/supply an explicit NIC id/
		);
		expect(nextAttachmentId('vm-1', 'net-2', dense.slice(0, -1))).toBe(
			`${base}-${MAX_DERIVED_ATTACHMENT_SUFFIX}`
		);
	});

	it('derives bounded valid deterministic ids for bases longer than 128 characters', () => {
		const vm = 'v'.repeat(100);
		const network = 'n'.repeat(100);
		const first = derivedAttachmentIdCandidate(vm, network, null);
		const second = derivedAttachmentIdCandidate(vm, network, 2);
		expect(first).toBe(
			`${'v'.repeat(100)}-${'n'.repeat(10)}-723a7d6f8987f8e0`
		);
		expect(second).toBe(
			`${'v'.repeat(100)}-${'n'.repeat(8)}-6be08c185785902d-2`
		);
		expect(first.length).toBe(128);
		expect(second.length).toBe(128);
		expect(first).not.toBe(second);
		expect(derivedAttachmentIdCandidate(vm, network, null)).toBe(first);
		const attach = buildAttachNicPayload({
			vmId: vm,
			networkId: network,
			macAddress: '',
			attachmentId: first
		});
		expect(attach.ok).toBe(true);
	});

	it('normalizes network list rows for the picker', () => {
		expect(
			normalizeNetworkOptions([
				{ network_id: 'net-2', name: 'app-net' },
				{ network_id: 'net-1', display_name: 'default-net' },
				{ network_id: '' }
			])
		).toEqual([
			{ network_id: 'net-2', name: 'app-net' },
			{ network_id: 'net-1', name: 'default-net' }
		]);
	});
});
