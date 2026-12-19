import { render, screen, fireEvent, cleanup } from '@testing-library/svelte';
import { describe, expect, it, vi, afterEach } from 'vitest';
import ConfirmDialog from './ConfirmDialog.svelte';

describe('ConfirmDialog.svelte', () => {
	afterEach(() => {
		cleanup();
	});
    it('does not render when open is false', () => {
        render(ConfirmDialog, { 
            props: { 
                open: false, 
                title: 'Confirm', 
                description: 'Description', 
                onConfirm: vi.fn() 
            } 
        });
        expect(screen.queryByText('Confirm')).toBeNull();
    });

    it('renders title and description when open', () => {
        render(ConfirmDialog, { 
            props: { 
                open: true, 
                title: 'Confirm Action', 
                description: 'Are you sure you want to do this?', 
                onConfirm: vi.fn() 
            } 
        });
        expect(screen.getByText('Confirm Action')).toBeTruthy();
        expect(screen.getByText('Are you sure you want to do this?')).toBeTruthy();
    });

    it('emits onConfirm when confirm button is clicked', async () => {
        const handleConfirm = vi.fn();
        render(ConfirmDialog, { 
            props: { 
                open: true, 
                title: 'Confirm Title', 
                description: 'Desc', 
                confirmText: 'Yes, Confirm',
                onConfirm: handleConfirm 
            } 
        });
        
        await fireEvent.click(screen.getByText("Yes, Confirm"));
        expect(handleConfirm).toHaveBeenCalled();
    });

    it('uses unique labelled heading IDs when two dialogs are mounted', () => {
        render(ConfirmDialog, {
            props: {
                open: true,
                title: 'First Title',
                description: 'First description',
                onConfirm: vi.fn()
            }
        });
        render(ConfirmDialog, {
            props: {
                open: true,
                title: 'Second Title',
                description: 'Second description',
                onConfirm: vi.fn()
            }
        });

        // The topmost FocusTrap marks lower dialogs inert, so inspect DOM
        // directly rather than the accessible tree to compare both IDs.
        const dialogs = Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]'));
        expect(dialogs).toHaveLength(2);
        const labelIds = dialogs.map((dialog) => dialog.getAttribute('aria-labelledby'));
        expect(labelIds.every(Boolean)).toBe(true);
        expect(new Set(labelIds).size).toBe(2);
        expect(labelIds).not.toContain('modal-title');
        expect(document.getElementById(labelIds[0]!)?.textContent).toBe('First Title');
        expect(document.getElementById(labelIds[1]!)?.textContent).toBe('Second Title');

        const ids = Array.from(document.querySelectorAll('[id]')).map((el) => el.id);
        expect(new Set(ids).size).toBe(ids.length);
    });
});
