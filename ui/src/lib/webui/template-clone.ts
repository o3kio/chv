/**
 * Pure payload/state helpers for creating an instance from a VM template.
 *
 * The BFF clone route prioritizes `custom_user_data` over `variables`, and
 * substitutes `variables` only into the VM template's own cloud-init config.
 * A selected cloud-init template is rendered by the UI preview endpoint, so
 * its exact rendered text must travel as `custom_user_data` with no template
 * variables — otherwise the selected script is silently dropped and any
 * literal placeholder in the rendered text could be substituted twice.
 *
 * With no cloud-init template selected, the VM template's default cloud-init
 * is submitted verbatim with no variables. The UI does not expose editable
 * variables for that default, so sending leftover variables would make the
 * BFF substitute placeholders that the review pane never showed.
 */

export interface TemplateCloneCloudInitInput {
	useCustomUserData: boolean;
	customUserData: string;
	cloudInitTemplateId: string;
	renderedPreview: string;
	previewLoading: boolean;
	previewError: string;
	templateDefaultUserData?: string;
}

export interface TemplateCloneCloudInitPayload {
	variables: Record<string, string>;
	custom_user_data?: string;
	reviewedUserData: string;
	error?: string;
}

export function buildTemplateCloneCloudInitPayload(
	input: TemplateCloneCloudInitInput
): TemplateCloneCloudInitPayload {
	if (input.useCustomUserData) {
		return {
			variables: {},
			custom_user_data: input.customUserData,
			reviewedUserData: input.customUserData
		};
	}
	if (input.cloudInitTemplateId) {
		if (input.previewError) {
			return {
				variables: {},
				custom_user_data: input.renderedPreview,
				reviewedUserData: input.renderedPreview,
				error: `Selected cloud-init template could not be rendered: ${input.previewError}`
			};
		}
		if (input.previewLoading) {
			return {
				variables: {},
				custom_user_data: input.renderedPreview,
				reviewedUserData: input.renderedPreview,
				error: 'Selected cloud-init template is still rendering. Wait for the exact payload before creating the instance.'
			};
		}
		return {
			variables: {},
			custom_user_data: input.renderedPreview,
			reviewedUserData: input.renderedPreview
		};
	}
	const defaultUserData = input.templateDefaultUserData ?? '';
	return {
		variables: {},
		reviewedUserData: defaultUserData
	};
}

export type TemplateReferenceState =
	| 'not-referenced'
	| 'loading'
	| 'error'
	| 'found'
	| 'empty'
	| 'missing';

export function templateReferenceState(
	referenceId: string | null | undefined,
	itemIds: string[],
	status: 'idle' | 'loading' | 'ready' | 'error'
): TemplateReferenceState {
	const trimmed = (referenceId ?? '').trim();
	if (!trimmed || trimmed === 'default') return 'not-referenced';
	if (status === 'idle' || status === 'loading') return 'loading';
	if (status === 'error') return 'error';
	if (itemIds.includes(trimmed)) return 'found';
	if (itemIds.length === 0) return 'empty';
	return 'missing';
}
