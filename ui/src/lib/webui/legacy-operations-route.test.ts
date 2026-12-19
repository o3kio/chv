import { describe, expect, it } from 'vitest';
import { load as loadTaskRedirect } from '../../routes/operations/[id]/+page';
import { load as loadOperationsRedirect } from '../../routes/operations/+page';

describe('legacy operations routes', () => {
	it('redirects /operations/{id} to canonical /tasks/{id}', async () => {
		expect.assertions(2);
		try {
			await loadTaskRedirect({ params: { id: 'task-1' } } as never);
		} catch (error) {
			const redirectError = error as { status?: number; location?: string };
			expect(redirectError.status).toBe(307);
			expect(redirectError.location).toBe('/tasks/task-1');
		}
	});

	it('redirects /operations to /tasks', async () => {
		expect.assertions(2);
		try {
			await loadOperationsRedirect({} as never);
		} catch (error) {
			const redirectError = error as { status?: number; location?: string };
			expect(redirectError.status).toBe(307);
			expect(redirectError.location).toBe('/tasks');
		}
	});
});
