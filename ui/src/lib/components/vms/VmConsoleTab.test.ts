import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { InstanceActionDefinition } from '#lib/api/types.ts';

vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));
vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token'),
	getStoredRole: vi.fn().mockReturnValue('operator')
}));
vi.mock('xterm', () => ({
	Terminal: class {
		buffer = { active: { length: 0, getLine: () => null } };
		writeln = vi.fn();
		write = vi.fn();
		clear = vi.fn();
		loadAddon = vi.fn();
		open = vi.fn();
		dispose = vi.fn();
		onData() {
			return { dispose: () => {} };
		}
		onResize() {
			return { dispose: () => {} };
		}
		paste = vi.fn();
	}
}));
vi.mock('xterm-addon-fit', () => ({ FitAddon: class { fit = vi.fn(); } }));

import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';
import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
import VmConsole from './VmConsole.svelte';
import VmConsoleTab from './VmConsoleTab.svelte';

const restartAction = (overrides: Partial<InstanceActionDefinition> = {}) =>
	({
		id: 'restart',
		label: 'Restart',
		enabled: true,
		dangerous: false,
		requiresConfirmation: false,
		placement: 'toolbar',
		...overrides
	}) as InstanceActionDefinition;

function seedAccepted(taskId: string) {
	const context = {
		action: 'RebootVm',
		actionLabel: 'Restart instance',
		targetKind: 'vm',
		targetId: 'vm-1',
		targetLabel: 'web-server',
		expectOperationReference: true
	};
	const normalized = normalizeMutationResponse(
		{ accepted: true, task_id: taskId, vm_id: 'vm-1' },
		context
	);
	return operationOutcomes.recordAccepted(context, normalized, { vm_id: 'vm-1' });
}

function baseProps(overrides: Record<string, unknown> = {}) {
	return {
		vmId: 'vm-1',
		vmName: 'web-server',
		consoleLoading: false,
		liveConsoleUrl: '/ws/console',
		liveConsoleToken: 'short-lived-ticket',
		VmConsoleComponent: VmConsole,
		running: false,
		getConsoleUrl: async () => ({ url: '/ws/console', token: 'short-lived-ticket' }),
		consoleExpiresAt: undefined,
		restartAction: restartAction(),
		onRestart: vi.fn(),
		...overrides
	};
}

vi.stubGlobal(
	'ResizeObserver',
	class {
		observe = vi.fn();
		disconnect = vi.fn();
	}
);

describe('VmConsoleTab restart instance action', () => {
	beforeEach(() => {
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	it('disables restart when existing VM action gating denies it and never mutates', async () => {
		const onRestart = vi.fn();
		render(VmConsoleTab, {
			props: baseProps({
				restartAction: restartAction({
					enabled: false,
					disabledReason: 'Power state not observed'
				}),
				onRestart
			})
		});

		const restart = screen.getByRole('button', {
			name: 'Restart instance'
		}) as HTMLButtonElement;
		expect(restart.disabled).toBe(true);
		expect(restart.getAttribute('title')).toContain('Power state not observed');
		expect(restart.getAttribute('title')).toContain('Not Ctrl-Alt-Del');
		await fireEvent.click(restart);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(onRestart).not.toHaveBeenCalled();
	});

	it('disables restart for viewer role using the shared role-aware gating', async () => {
		const actions = resolveInstanceActions({
			status: 'running',
			role: 'viewer',
			roleResolved: true
		});
		const viewerRestart = actions.find((action) => action.id === 'restart') ?? null;
		const onRestart = vi.fn();
		render(VmConsoleTab, {
			props: baseProps({
				running: true,
				restartAction: viewerRestart,
				onRestart
			})
		});

		const restart = screen.getByRole('button', {
			name: 'Restart instance'
		}) as HTMLButtonElement;
		expect(restart.disabled).toBe(true);
		expect(restart.getAttribute('title')).toContain('Requires operator or admin role');
		expect(restart.getAttribute('title')).toContain('VMM-level restart (RebootVm)');
		expect(restart.getAttribute('title')).toContain('Not Ctrl-Alt-Del');
		await fireEvent.click(restart);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(onRestart).not.toHaveBeenCalled();
	});

	it('opens the truthful confirmation dialog and cancel does not mutate', async () => {
		const onRestart = vi.fn();
		render(VmConsoleTab, { props: baseProps({ onRestart }) });

		await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
		const dialog = await screen.findByRole('dialog');
		expect(within(dialog).getByText('VMM-level restart (RebootVm)')).toBeTruthy();
		expect(within(dialog).getByText(/may be interrupted/)).toBeTruthy();
		expect(within(dialog).getByText(/This is not Ctrl-Alt-Del/)).toBeTruthy();

		await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(onRestart).not.toHaveBeenCalled();
	});

	it('confirms restart and shows the accepted task outcome notice', async () => {
		seedAccepted('task-restart-1');
		const onRestart = vi.fn(async () => ({
			ok: true,
			taskId: 'task-restart-1',
			outcomePhase: null
		}));
		render(VmConsoleTab, { props: baseProps({ onRestart }) });

		await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: /Restart instance web-server/i })
		);

		await waitFor(() => expect(onRestart).toHaveBeenCalledTimes(1));
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		const notice = await screen.findByTestId('operation-outcome');
		expect(notice.textContent).toContain('task-restart-1');
		expect(notice.textContent).toContain('Accepted');
		expect(screen.queryByRole('button', { name: /Ctrl-Alt-Del/i })).toBeNull();
	});

	it('updates the notice when the restart task finishes or fails', async () => {
		seedAccepted('task-restart-2');
		const onRestart = vi.fn(async () => ({
			ok: true,
			taskId: 'task-restart-2',
			outcomePhase: null
		}));
		render(VmConsoleTab, { props: baseProps({ onRestart }) });
		await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: /Restart instance web-server/i })
		);
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

		operationOutcomes.recordTerminalTask({
			task_id: 'task-restart-2',
			status: 'Failed',
			operation: 'RebootVm',
			error_code: 'REBOOT_FAILED',
			error_message: 'VMM refused reboot'
		});
		await waitFor(() =>
			expect(screen.getByTestId('operation-outcome').textContent).toContain('Failed')
		);
		expect(screen.getByTestId('operation-outcome').textContent).toContain('REBOOT_FAILED');
	});

	it('shows failure outcome detail when the restart mutation is rejected or ambiguous', async () => {
		const context = {
			action: 'RebootVm',
			actionLabel: 'Restart instance',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-server'
		};
		const key = operationOutcomes.begin(context);
		operationOutcomes.recordAmbiguous(context, 'request timed out', key);
		const onRestart = vi.fn(async () => ({
			ok: false,
			taskId: null,
			outcomePhase: 'ambiguous' as const,
			outcomeKey: key
		}));
		render(VmConsoleTab, {
			props: baseProps({ onRestart })
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: /Restart instance web-server/i })
		);

		await waitFor(() => expect(onRestart).toHaveBeenCalledTimes(1));
		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.textContent).toContain('Outcome unknown');
		expect(notice.textContent).toContain('request timed out');
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('exits fullscreen before opening the restart confirmation dialog', async () => {
		const originalRequest = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'requestFullscreen');
		const originalExit = Object.getOwnPropertyDescriptor(document, 'exitFullscreen');
		const originalElement = Object.getOwnPropertyDescriptor(document, 'fullscreenElement');
		const originalEnabled = Object.getOwnPropertyDescriptor(document, 'fullscreenEnabled');
		let fullscreenElement: Element | null = null;
		let resolveExit: (() => void) | undefined;
		const requestFullscreen = vi.fn(async function (this: HTMLElement) {
			fullscreenElement = this;
			document.dispatchEvent(new Event('fullscreenchange'));
		});
		const exitFullscreen = vi.fn(
			() =>
				new Promise<void>((resolve) => {
					resolveExit = () => {
						fullscreenElement = null;
						document.dispatchEvent(new Event('fullscreenchange'));
						resolve();
					};
				})
		);
		Object.defineProperty(HTMLElement.prototype, 'requestFullscreen', {
			configurable: true,
			writable: true,
			value: requestFullscreen
		});
		Object.defineProperty(document, 'fullscreenElement', {
			configurable: true,
			get: () => fullscreenElement
		});
		Object.defineProperty(document, 'exitFullscreen', {
			configurable: true,
			writable: true,
			value: exitFullscreen
		});
		Object.defineProperty(document, 'fullscreenEnabled', {
			configurable: true,
			value: true
		});

		try {
			const onRestart = vi.fn();
			render(VmConsoleTab, { props: baseProps({ running: true, onRestart }) });
			const consoleWrapper = document.querySelector('.console-wrapper') as HTMLElement;
			expect(consoleWrapper).toBeTruthy();
			const enter = screen.getByRole('button', {
				name: 'Enter fullscreen'
			}) as HTMLButtonElement;
			expect(enter.disabled).toBe(false);
			await fireEvent.click(enter);
			await waitFor(() => expect(document.fullscreenElement).toBe(consoleWrapper));
			expect(screen.getByRole('button', { name: 'Exit fullscreen' })).toBeTruthy();

			await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
			await waitFor(() => expect(exitFullscreen).toHaveBeenCalledTimes(1));
			expect(screen.queryByRole('dialog')).toBeNull();
			expect(onRestart).not.toHaveBeenCalled();

			resolveExit?.();
			await waitFor(() => expect(document.fullscreenElement).toBeNull());
			const dialog = await screen.findByRole('dialog');
			expect(within(dialog).getByText('VMM-level restart (RebootVm)')).toBeTruthy();
			await fireEvent.click(within(dialog).getByRole('button', { name: /^Cancel$/ }));
			await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
			expect(screen.getByRole('button', { name: 'Enter fullscreen' })).toBeTruthy();
		} finally {
			if (originalRequest) {
				Object.defineProperty(HTMLElement.prototype, 'requestFullscreen', originalRequest);
			} else {
				delete (HTMLElement.prototype as unknown as Record<string, unknown>).requestFullscreen;
			}
			if (originalExit) {
				Object.defineProperty(document, 'exitFullscreen', originalExit);
			} else {
				delete (document as unknown as Record<string, unknown>).exitFullscreen;
			}
			if (originalElement) {
				Object.defineProperty(document, 'fullscreenElement', originalElement);
			} else {
				delete (document as unknown as Record<string, unknown>).fullscreenElement;
			}
			if (originalEnabled) {
				Object.defineProperty(document, 'fullscreenEnabled', originalEnabled);
			} else {
				delete (document as unknown as Record<string, unknown>).fullscreenEnabled;
			}
		}
	});

	it('disables confirm with a visible reason when restart becomes pending after ambiguity', async () => {
		const context = {
			action: 'RebootVm',
			actionLabel: 'Restart instance',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-server'
		};
		const key = operationOutcomes.begin(context);
		operationOutcomes.recordAmbiguous(context, 'request timed out', key);
		const onRestart = vi.fn(async () => ({
			ok: false,
			taskId: null,
			outcomePhase: 'ambiguous' as const,
			outcomeKey: key
		}));
		const view = render(VmConsoleTab, { props: baseProps({ onRestart }) });
		await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: /Restart instance web-server/i })
		);
		await waitFor(() => expect(onRestart).toHaveBeenCalledTimes(1));
		await within(dialog).findByTestId('operation-outcome');

		await view.rerender(
			baseProps({
				onRestart,
				restartAction: restartAction({
					enabled: false,
					pending: true,
					disabledReason: 'Restart in progress'
				})
			})
		);
		const confirm = within(dialog).getByRole('button', {
			name: /Restart instance web-server/i
		}) as HTMLButtonElement;
		expect(confirm.disabled).toBe(true);
		expect(within(dialog).getByTestId('restart-dialog-disabled-reason').textContent).toContain(
			'Restart in progress'
		);
		await fireEvent.click(confirm);
		expect(onRestart).toHaveBeenCalledTimes(1);
	});

	it('shows a non-fabricated error when restart fails without a task reference', async () => {
		const onRestart = vi.fn(async () => ({
			ok: false,
			taskId: null,
			outcomePhase: null,
			outcomeKey: null
		}));
		render(VmConsoleTab, { props: baseProps({ onRestart }) });
		await fireEvent.click(screen.getByRole('button', { name: 'Restart instance' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: /Restart instance web-server/i })
		);

		const error = await within(dialog).findByTestId('restart-dialog-error');
		expect(error.textContent).toContain('failed before a task could be confirmed');
		expect(screen.getByRole('dialog')).toBeTruthy();
	});
});
