import { render, screen, cleanup, fireEvent, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const spies = vi.hoisted(() => {
	(globalThis as Record<string, unknown>).__sveltekit_dev = {
		env: { PUBLIC_CHV_API_BASE_URL: '' }
	};
	return {
		injectNmiFromDetail: vi.fn(),
		readStoredRoleHint: vi.fn(() => 'admin')
	};
});

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/vms/vm-1') }
}));
vi.mock('#lib/webui/vm-detail-actions.ts', () => ({
	deleteVmFromDetail: vi.fn(async () => true),
	executeConsoleRestart: vi.fn(async () => ({
		ok: true,
		taskId: 'op-1',
		outcomePhase: null
	})),
	executeVmLifecycleActionDetailed: vi.fn(async () => ({
		ok: true,
		taskId: 'op-1',
		outcomePhase: null
	})),
	injectNmiFromDetail: spies.injectNmiFromDetail,
	migrateVmFromDetail: vi.fn(async () => true),
	readStoredRoleHint: spies.readStoredRoleHint
}));

vi.mock('#lib/webui/vm-detail-refresh.svelte.ts', () => {
	class VmDetailRefreshController {
		detail;
		pendingAction = null;
		notice = null;
		constructor(options: { initialDetail: unknown }) {
			this.detail = options.initialDetail;
		}
		start() {}
		destroy() {}
		syncIncomingDetail() {}
		reconcilePending() {}
		async runPendingAction(_action: string, execute: () => Promise<unknown>) {
			const result = (await execute()) as { ok?: boolean };
			return result?.ok ?? false;
		}
		async runTransientAction(_action: string, execute: () => Promise<boolean>) {
			return await execute();
		}
	}
	return { VmDetailRefreshController };
});

vi.mock('#lib/webui/vm-detail-data.svelte.ts', () => {
	class VmDetailDataController {
		consoleLoading = false;
		liveConsoleUrl = undefined;
		liveConsoleToken = undefined;
		liveConsoleExpiresAt = undefined;
		VmConsoleComponent = null;
		bootLog = '';
		bootLogLoading = false;
		snapshots: unknown[] = [];
		snapshotsLoading = false;
		snapshotsError = null;
		events: unknown[] = [];
		eventsLoading = false;
		eventsError = null;
		destroy() {}
		refreshConsoleConnection() {
			return Promise.resolve({ url: '', token: '' });
		}
		loadSnapshots() {}
		loadEvents() {}
	}
	return { VmDetailDataController };
});

import VmDetailPage from './+page.svelte';

const detail = {
	state: 'ready',
	currentTab: 'summary',
	summary: {
		vm_id: 'vm-1',
		name: 'web-server',
		node_id: 'node-a',
		power_state: 'Running',
		desired_power_state: 'Running',
		desired_generation: 3,
		platform_uuid: null,
		observed_power_state: 'Running',
		power_state_source: 'observed',
		runtime_status: 'Running',
		explicit_observed_power_state: 'Running',
		health: 'healthy',
		cpu: '2',
		memory: '4 GiB',
		attached_volumes: [],
		attached_nics: [],
		snapshot_count: 0,
		description: null,
		labels: {}
	},
	sections: [
		{ id: 'summary', label: 'Summary' },
		{ id: 'hardware', label: 'Hardware' }
	],
	recent_tasks: [],
	configuration: []
};

function renderPage() {
	return render(VmDetailPage, {
		props: {
			data: {
				detail,
				requestedVmId: 'vm-1'
			} as never
		}
	});
}

describe('VM detail NMI wiring', () => {
	beforeEach(() => {
		spies.injectNmiFromDetail.mockReset();
		spies.injectNmiFromDetail.mockResolvedValue(true);
		spies.readStoredRoleHint.mockReturnValue('admin');
	});

	afterEach(() => {
		cleanup();
	});

	it('opens the warning dialog from More actions and sends nothing on cancel', async () => {
		renderPage();
		await fireEvent.click(await screen.findByRole('button', { name: 'More actions' }));
		const nmi = await screen.findByRole('menuitem', { name: /Inject NMI/ });
		expect(nmi.getAttribute('aria-disabled')).toBe('false');
		await fireEvent.click(nmi);

		const dialog = await screen.findByRole('dialog');
		expect(within(dialog).getByText('This may crash the guest OS')).toBeTruthy();
		expect(spies.injectNmiFromDetail).not.toHaveBeenCalled();

		await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(spies.injectNmiFromDetail).not.toHaveBeenCalled();
	});

	it('sends the NMI mutation only after confirmation', async () => {
		renderPage();
		await fireEvent.click(await screen.findByRole('button', { name: 'More actions' }));
		await fireEvent.click(await screen.findByRole('menuitem', { name: /Inject NMI/ }));
		const dialog = await screen.findByRole('dialog');
		expect(spies.injectNmiFromDetail).not.toHaveBeenCalled();

		await fireEvent.click(within(dialog).getByRole('button', { name: /Inject NMI into instance/ }));
		await waitFor(() =>
			expect(spies.injectNmiFromDetail).toHaveBeenCalledWith('vm-1', 'web-server')
		);
		expect(spies.injectNmiFromDetail).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('keeps NMI disabled for operator role hints', async () => {
		spies.readStoredRoleHint.mockReturnValue('operator');
		renderPage();
		await fireEvent.click(await screen.findByRole('button', { name: 'More actions' }));
		const nmi = await screen.findByRole('menuitem', { name: /Inject NMI/ });
		expect(nmi.getAttribute('aria-disabled')).toBe('true');
		expect(nmi.textContent).toContain('Requires admin role');
		await fireEvent.click(nmi);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(spies.injectNmiFromDetail).not.toHaveBeenCalled();
	});
});
