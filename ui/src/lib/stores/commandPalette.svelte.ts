import { registerSessionResetListener } from './session-reset.ts';
let isOpen = $state(false);

export function getIsOpen(): boolean {
	return isOpen;
}

export function openCommandPalette(): void {
	isOpen = true;
}

export function closeCommandPalette(): void {
	isOpen = false;
}

export function setCommandPaletteOpen(open: boolean): void {
	isOpen = open;
}

registerSessionResetListener(closeCommandPalette);
