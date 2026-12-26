import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import VmConsoleToolbar from './VmConsoleToolbar.svelte';

function baseProps(overrides: Record<string, unknown> = {}) {
	return {
		vmId: 'vm-1',
		statusText: 'Connected',
		connected: true,
		copied: false,
		wsError: '',
		onCopy: vi.fn(),
		onDownload: vi.fn(),
		onPaste: vi.fn(),
		onToggleFullscreen: vi.fn(),
		onDisconnect: vi.fn(),
		onReconnect: vi.fn(),
		...overrides
	};
}

describe('VmConsoleToolbar ergonomics actions', () => {
	afterEach(() => cleanup());

	it('enables paste and exposes fullscreen labels when connected', async () => {
		const props = baseProps();
		render(VmConsoleToolbar, { props });

		const paste = screen.getByRole('button', { name: 'Paste from clipboard' }) as HTMLButtonElement;
		const fullscreen = screen.getByRole('button', { name: 'Enter fullscreen' }) as HTMLButtonElement;
		expect(paste.disabled).toBe(false);
		expect(fullscreen.disabled).toBe(false);

		await fireEvent.click(paste);
		await fireEvent.click(fullscreen);
		expect(props.onPaste).toHaveBeenCalledTimes(1);
		expect(props.onToggleFullscreen).toHaveBeenCalledTimes(1);
	});

	it('disables paste when disconnected without disabling copy/download', () => {
		const props = baseProps({ connected: false, statusText: 'Disconnected' });
		render(VmConsoleToolbar, { props });

		const paste = screen.getByRole('button', { name: 'Paste from clipboard' }) as HTMLButtonElement;
		expect(paste.disabled).toBe(true);
		expect(paste.getAttribute('title')).toBe('Connect to paste from clipboard');
		expect(
			(screen.getByRole('button', { name: 'Copy terminal contents' }) as HTMLButtonElement)
				.disabled
		).toBe(false);
		expect(
			(screen.getByRole('button', { name: 'Download terminal contents' }) as HTMLButtonElement)
				.disabled
		).toBe(false);
	});

	it('labels fullscreen exit and disables it when unsupported', async () => {
		const props = baseProps({ fullscreen: true });
		const { rerender } = render(VmConsoleToolbar, { props });

		const exit = screen.getByRole('button', { name: 'Exit fullscreen' }) as HTMLButtonElement;
		expect(exit.disabled).toBe(false);
		await fireEvent.click(exit);
		expect(props.onToggleFullscreen).toHaveBeenCalledTimes(1);

		await rerender({ ...props, fullscreen: false, fullscreenAvailable: false });
		const unsupported = screen.getByRole('button', {
			name: 'Enter fullscreen'
		}) as HTMLButtonElement;
		expect(unsupported.disabled).toBe(true);
		expect(unsupported.getAttribute('title')).toBe(
			'Fullscreen is not supported in this browser'
		);
	});

	it('shows action notices as a non-destructive status message', () => {
		render(VmConsoleToolbar, {
			props: baseProps({ actionNotice: 'Paste failed: clipboard access denied or unavailable.' })
		});

		const notice = screen.getByTestId('console-action-notice');
		expect(notice.getAttribute('role')).toBe('status');
		expect(notice.textContent).toContain('clipboard access denied or unavailable');
	});

	it('keeps existing connection controls unchanged', async () => {
		const connectedProps = baseProps();
		const { rerender } = render(VmConsoleToolbar, { props: connectedProps });
		expect(screen.getByRole('button', { name: 'Disconnect from console' })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Disconnect from console' }));
		expect(connectedProps.onDisconnect).toHaveBeenCalledTimes(1);

		const disconnectedProps = baseProps({ connected: false, statusText: 'Disconnected' });
		await rerender(disconnectedProps);
		expect(screen.getByRole('button', { name: 'Reconnect to console' })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Reconnect to console' }));
		expect(disconnectedProps.onReconnect).toHaveBeenCalledTimes(1);
	});

	it('keeps hiding connect controls while refreshing the token', () => {
		render(VmConsoleToolbar, {
			props: baseProps({ statusText: 'Refreshing token...' })
		});
		expect(screen.queryByRole('button', { name: 'Disconnect from console' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Reconnect to console' })).toBeNull();
	});

	it('renders a truthful Restart instance control and invokes the callback', async () => {
		const onRestart = vi.fn();
		render(VmConsoleToolbar, {
			props: baseProps({
				restartEnabled: true,
				restartDisabledReason: '',
				restartPending: false,
				onRestart
			})
		});

		const restart = screen.getByRole('button', {
			name: 'Restart instance'
		}) as HTMLButtonElement;
		expect(restart.disabled).toBe(false);
		expect(restart.textContent).toContain('Restart instance');
		const title = restart.getAttribute('title') ?? '';
		expect(title).toContain('VMM-level restart (RebootVm)');
		expect(title).toContain('May interrupt a running guest');
		expect(title).toContain('Not Ctrl-Alt-Del');
		expect(screen.queryByRole('button', { name: /Ctrl-Alt-Del/i })).toBeNull();

		await fireEvent.click(restart);
		expect(onRestart).toHaveBeenCalledTimes(1);
	});

	it('disables Restart instance with the existing action gating reason', async () => {
		const onRestart = vi.fn();
		render(VmConsoleToolbar, {
			props: baseProps({
				restartEnabled: false,
				restartDisabledReason: 'Power state not observed',
				onRestart
			})
		});

		const restart = screen.getByRole('button', {
			name: 'Restart instance'
		}) as HTMLButtonElement;
		expect(restart.disabled).toBe(true);
		expect(restart.getAttribute('title')).toContain('Power state not observed');
		expect(restart.getAttribute('title')).toContain('VMM-level restart (RebootVm)');
		expect(restart.getAttribute('title')).toContain('Not Ctrl-Alt-Del');
		await fireEvent.click(restart);
		expect(onRestart).not.toHaveBeenCalled();
	});

	it('hides the Restart instance control when the console has no restart callback', () => {
		render(VmConsoleToolbar, { props: baseProps() });
		expect(screen.queryByRole('button', { name: 'Restart instance' })).toBeNull();
	});
});
