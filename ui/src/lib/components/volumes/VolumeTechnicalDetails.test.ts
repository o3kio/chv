import { cleanup, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VolumeTechnicalDetails from './VolumeTechnicalDetails.svelte';
import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';

function makeDetail(
	readOnly: boolean | undefined,
	recentTasks: VolumeDetailModel['recent_tasks'] = []
): VolumeDetailModel {
	return {
		state: 'ready',
		currentTab: 'summary',
		summary: {
			volume_id: 'vol-1',
			name: 'root-volume',
			node_id: 'node-1',
			size: '20 GiB',
			status: 'Attached',
			desired_generation: 2,
			health: 'healthy',
			attached_vm_id: 'vm-1',
			attached_vm_name: 'web-server',
			device_name: 'vda',
			read_only: readOnly,
			volume_kind: 'localdisk',
			storage_class: 'local',
			last_task: 'volume-attached'
		},
		sections: [{ id: 'summary', label: 'Summary' }],
		recent_tasks: recentTasks,
		configuration: []
	};
}

function readOnlyProperty(): HTMLElement {
	const label = screen.getByText('Read only', { selector: 'span' });
	return label.parentElement!;
}

describe('VolumeTechnicalDetails', () => {
	afterEach(() => cleanup());

	it('shows Not available with an explanation when read_only is missing', () => {
		render(VolumeTechnicalDetails, { props: { detail: makeDetail(undefined) } });
		const property = readOnlyProperty();
		expect(within(property).getByText('Not available')).toBeTruthy();
		expect(
			within(property).getByText('Read-only flag was not supplied by the control plane.')
		).toBeTruthy();
	});

	it('renders explicit false as No and explicit true as Yes', async () => {
		const { rerender } = render(VolumeTechnicalDetails, {
			props: { detail: makeDetail(false) }
		});
		expect(within(readOnlyProperty()).getByText('No')).toBeTruthy();
		expect(
			screen.queryByText('Read-only flag was not supplied by the control plane.')
		).toBeNull();

		await rerender({ detail: makeDetail(true) });
		expect(within(readOnlyProperty()).getByText('Yes')).toBeTruthy();
	});

	it('tones rejected recorded failures as failed via the shared task vocabulary', () => {
		render(VolumeTechnicalDetails, {
			props: {
				detail: makeDetail(false, [
					{
						task_id: 'task-rejected',
						status: 'Rejected',
						summary: 'Attach volume',
						operation: 'AttachVolume',
						started_unix_ms: 1,
						error_code: 'POLICY_REJECTED'
					}
				])
			}
		});
		const failures = screen.getByTestId('recorded-failures');
		const badge = within(failures).getByText('Rejected', { exact: true });
		expect(badge.getAttribute('data-tone')).toBe('failed');
	});

	it('sanitizes recorded failure diagnostics while preserving complete non-sensitive prose', () => {
		render(VolumeTechnicalDetails, {
			props: {
				detail: makeDetail(false, [
					{
						task_id: 'task-failed',
						status: 'Failed',
						summary: 'Attach volume',
						operation: 'AttachVolume',
						started_unix_ms: 1,
						error_code: 'ATTACH_FAILED',
						error_message: [
							'Attach failed: device vdb is already in use.',
							'Detach the device and retry.',
							'password=volume-password-secret',
							'Authorization: Bearer volume-bearer-secret',
							'session_token=volume-session-secret',
							'PATH=/usr/local/sbin:/usr/bin',
							'failure context {"env":{"PATH":"/opt/volume-secret-path"}}'
						].join('\n')
					}
				])
			}
		});

		const failures = screen.getByTestId('recorded-failures');
		const text = failures.textContent ?? '';
		expect(text).toContain('Attach failed: device vdb is already in use.');
		expect(text).toContain('Detach the device and retry.');
		for (const secret of [
			'volume-password-secret',
			'volume-bearer-secret',
			'volume-session-secret',
			'/usr/local/sbin',
			'/opt/volume-secret-path'
		]) {
			expect(text).not.toContain(secret);
		}
	});
});
