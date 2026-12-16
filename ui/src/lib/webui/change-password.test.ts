import { afterEach, describe, expect, it, vi } from 'vitest';

import {
	MIN_PASSWORD_LENGTH,
	changePassword,
	validatePasswordChange
} from './change-password.ts';

describe('change-password helpers', () => {
	afterEach(() => {
		vi.unstubAllGlobals();
	});

	it('requires every field', () => {
		expect(validatePasswordChange('', 'new-password', 'new-password')).toBe(
			'All fields are required'
		);
	});

	it('requires the confirmation to match', () => {
		expect(validatePasswordChange('old-password', 'new-password', 'different')).toBe(
			'New password and confirmation do not match'
		);
	});

	it('enforces the existing minimum length', () => {
		expect(validatePasswordChange('old-password', 'short', 'short')).toBe(
			`New password must be at least ${MIN_PASSWORD_LENGTH} characters`
		);
	});

	it('accepts a complete valid rotation', () => {
		expect(
			validatePasswordChange('old-password', 'a-secure-password', 'a-secure-password')
		).toBe('');
	});

	it('posts the rotation with the session cookie and existing payload shape', async () => {
		const fetchMock = vi.fn().mockResolvedValue({ ok: true, status: 200 });
		vi.stubGlobal('fetch', fetchMock);

		await changePassword('old-password', 'a-secure-password');

		expect(fetchMock).toHaveBeenCalledWith('/v1/auth/change-password', {
			method: 'POST',
			credentials: 'include',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({
				current_password: 'old-password',
				new_password: 'a-secure-password'
			})
		});
	});

	it('surfaces the BFF error message', async () => {
		vi.stubGlobal(
			'fetch',
			vi.fn().mockResolvedValue({
				ok: false,
				status: 400,
				headers: { get: () => 'application/json' },
				json: async () => ({ error: { message: 'Current password is incorrect' } })
			})
		);

		await expect(changePassword('wrong', 'a-secure-password')).rejects.toThrow(
			'Current password is incorrect'
		);
	});
});