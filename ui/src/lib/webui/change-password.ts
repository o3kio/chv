export const MIN_PASSWORD_LENGTH = 12;

export function validatePasswordChange(
	currentPassword: string,
	newPassword: string,
	confirmPassword: string
): string {
	if (!currentPassword || !newPassword || !confirmPassword) {
		return 'All fields are required';
	}
	if (newPassword !== confirmPassword) {
		return 'New password and confirmation do not match';
	}
	if (newPassword.length < MIN_PASSWORD_LENGTH) {
		return `New password must be at least ${MIN_PASSWORD_LENGTH} characters`;
	}
	return '';
}

/**
 * POST the password rotation. Auth travels in the HttpOnly session cookie;
 * there is no token for the caller to read (#660).
 */
export async function changePassword(
	currentPassword: string,
	newPassword: string
): Promise<void> {
	const response = await fetch('/v1/auth/change-password', {
		method: 'POST',
		credentials: 'include',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({
			current_password: currentPassword,
			new_password: newPassword
		})
	});

	if (!response.ok) {
		let message = `Password change failed (${response.status})`;
		const contentType = response.headers.get('content-type');
		if (contentType && contentType.includes('application/json')) {
			try {
				const data = await response.json();
				message = data.message || data.error?.message || message;
			} catch {
				// ignore JSON parse error
			}
		}
		throw new Error(message);
	}
}
