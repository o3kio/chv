import { describe, expect, it } from 'vitest';
import type { MediaBootGate } from '#lib/bff/types.ts';
import { buildDetailModel } from '#lib/webui/vm-detail-model.ts';
import {
	BOOT_ORDER_CAPABILITY_DISABLED_REASON,
	BOOT_ORDER_DIRECT_KERNEL_DISABLED_REASON,
	ISO_MEDIA_CAPABILITY_DISABLED_REASON,
	MEDIA_BOOT_STOPPED_DISABLED_REASON,
	bootOrderCandidates,
	buildBootOrderPayload,
	buildIsoMediaAttachPayload,
	buildIsoMediaDetachPayload,
	validateBootOrderSelection,
	validateIsoMediaSourcePath,
	resolveMediaBootGate
} from './vm-media.ts';

function gate(overrides: Partial<MediaBootGate> = {}): MediaBootGate {
	return {
		iso_media_attach_capability: true,
		boot_order_ordering_capability: true,
		stopped: true,
		boot_mode: 'firmware',
		firmware_boot: true,
		direct_kernel_boot: false,
		iso_media_attach_supported: true,
		boot_order_supported: true,
		...overrides
	};
}

describe('vm media/boot-order helpers', () => {
	it('fails closed when the gate is absent and explains each disabled state', () => {
		const absent = resolveMediaBootGate(null);
		expect(absent.isoMediaEnabled).toBe(false);
		expect(absent.bootOrderEnabled).toBe(false);
		expect(absent.isoMediaDisabledReason).toBe(ISO_MEDIA_CAPABILITY_DISABLED_REASON);
		expect(absent.bootOrderDisabledReason).toBe(BOOT_ORDER_CAPABILITY_DISABLED_REASON);

		const noCap = resolveMediaBootGate(
			gate({ iso_media_attach_capability: false, boot_order_ordering_capability: false })
		);
		expect(noCap.isoMediaDisabledReason).toBe(ISO_MEDIA_CAPABILITY_DISABLED_REASON);
		expect(noCap.bootOrderDisabledReason).toBe(BOOT_ORDER_CAPABILITY_DISABLED_REASON);

		const running = resolveMediaBootGate(gate({ stopped: false }));
		expect(running.isoMediaDisabledReason).toBe(MEDIA_BOOT_STOPPED_DISABLED_REASON);
		expect(running.bootOrderDisabledReason).toBe(MEDIA_BOOT_STOPPED_DISABLED_REASON);

		const direct = resolveMediaBootGate(
			gate({
				boot_mode: 'direct_kernel',
				firmware_boot: false,
				direct_kernel_boot: true,
				boot_order_supported: false
			})
		);
		expect(direct.isoMediaEnabled).toBe(true);
		expect(direct.bootOrderEnabled).toBe(false);
		expect(direct.bootOrderDisabledReason).toBe(BOOT_ORDER_DIRECT_KERNEL_DISABLED_REASON);

		const enabled = resolveMediaBootGate(gate());
		expect(enabled.isoMediaEnabled).toBe(true);
		expect(enabled.bootOrderEnabled).toBe(true);
	});

	it('validates absolute node-local ISO source paths and rejects unsafe syntax', () => {
		expect(validateIsoMediaSourcePath('/srv/chv-media/install.iso')).toBeNull();
		for (const [path, fragment] of [
			['relative.iso', 'absolute'],
			['/srv/media/../etc/passwd', '..'],
			['/srv/media/./a.iso', '.'],
			['//srv/media/a.iso', 'double slash'],
			['/srv/media/', 'regular file'],
			['https://example.com/a.iso', 'absolute'],
			['/srv/media/a\\b.iso', 'backslash'],
			['/srv/media/a\u0000b.iso', 'NUL'],
			['/srv/media/a\nb.iso', 'control']
		]) {
			expect(validateIsoMediaSourcePath(path), path).toContain(fragment);
		}
	});

	it('builds read-only attach, detach, and boot-order payloads with local validation', () => {
		const attach = buildIsoMediaAttachPayload({
			vmId: 'vm-1',
			sourcePath: ' /srv/chv-media/install.iso ',
			attachmentId: ' media-a ',
			expectedGeneration: 7,
			existingAttachmentIds: ['vol-1']
		});
		expect(attach).toEqual({
			ok: true,
			payload: {
				vm_id: 'vm-1',
				source_path: '/srv/chv-media/install.iso',
				attachment_id: 'media-a',
				read_only: true,
				expected_generation: 7
			}
		});
		expect(
			buildIsoMediaAttachPayload({
				vmId: 'vm-1',
				sourcePath: '/srv/chv-media/install.iso',
				attachmentId: 'vol-1',
				existingAttachmentIds: ['vol-1']
			})
		).toMatchObject({ ok: false });
		expect(
			buildIsoMediaAttachPayload({
				vmId: 'vm-1',
				sourcePath: '/srv/chv-media/install.iso',
				expectedGeneration: 0
			})
		).toMatchObject({ ok: false });

		expect(
			buildIsoMediaDetachPayload({
				vmId: 'vm-1',
				attachmentId: 'media-a',
				expectedGeneration: 2
			})
		).toEqual({
			ok: true,
			payload: { vm_id: 'vm-1', attachment_id: 'media-a', expected_generation: 2 }
		});

		expect(
			buildBootOrderPayload({
				vmId: 'vm-1',
				orderedAttachmentIds: ['vol-1', 'media-a']
			})
		).toEqual({
			ok: true,
			payload: { vm_id: 'vm-1', ordered_attachment_ids: ['vol-1', 'media-a'] }
		});
		expect(
			buildBootOrderPayload({ vmId: 'vm-1', orderedAttachmentIds: [] })
		).toEqual({ ok: true, payload: { vm_id: 'vm-1', ordered_attachment_ids: [] } });
		expect(
			buildBootOrderPayload({ vmId: 'vm-1', orderedAttachmentIds: ['vol-1', 'vol-1'] })
		).toMatchObject({ ok: false });
		expect(
			buildBootOrderPayload({ vmId: 'vm-1', orderedAttachmentIds: ['bad/id'] })
		).toMatchObject({ ok: false });
	});

	it('restricts boot-order candidates to attached storage and media ids', () => {
		const candidates = bootOrderCandidates(
			[
				{
					volume_id: 'vol-1',
					name: 'root',
					size: '20 GiB',
					device_name: 'vda',
					read_only: false,
					health: 'healthy'
				}
			],
			[
				{
					attachment_id: 'media-a',
					source_path: '/srv/chv-media/a.iso',
					desired_status: 'Attached',
					read_only: true
				},
				{
					attachment_id: 'media-detached',
					source_path: '/srv/chv-media/b.iso',
					desired_status: 'Detached',
					read_only: true
				}
			]
		);
		expect(candidates).toEqual(['vol-1', 'media-a']);
		expect(validateBootOrderSelection(['vol-1'], candidates)).toBeNull();
		expect(validateBootOrderSelection(['nic-1'], candidates)).toContain("'nic-1'");
	});

	it('carries additive media/boot fields through the detail model only when present', () => {
		const summary = {
			vm_id: 'vm-1',
			name: 'web',
			node_id: 'node-1',
			power_state: 'Stopped',
			health: 'healthy',
			cpu: '2',
			memory: '2 GiB',
			recent_tasks: []
		};
		const plain = buildDetailModel(summary, 'hardware');
		expect(plain.summary).not.toHaveProperty('media_attachments');
		expect(plain.summary).not.toHaveProperty('boot_order');
		expect(plain.summary).not.toHaveProperty('media_boot_gate');

		const media = [
			{
				attachment_id: 'media-a',
				source_path: '/srv/chv-media/a.iso',
				desired_status: 'Attached',
				read_only: true
			}
		];
		const enriched = buildDetailModel(
			{
				...summary,
				media_attachments: media,
				boot_order: ['vol-1', 'media-a'],
				media_boot_gate: gate()
			},
			'hardware'
		);
		expect(enriched.summary.media_attachments).toEqual(media);
		expect(enriched.summary.boot_order).toEqual(['vol-1', 'media-a']);
		expect(enriched.summary.media_boot_gate?.boot_order_ordering_capability).toBe(true);
	});
});
