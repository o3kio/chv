<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import { Download, Copy, ShieldAlert } from 'lucide-svelte';
	import type { EnrollmentInvitation, JoinBundle } from '#lib/bff/node-enrollment.ts';
	import {
		bundleInstallCommand,
		formatEnrollmentCountdown,
		formatSha256Fingerprint
	} from '#lib/webui/node-enrollment.ts';

	interface Props {
		invitation: EnrollmentInvitation;
		bundle: JoinBundle;
		filename: string;
		nowMs: number;
		copied: boolean;
		onDownload: () => void;
		onCopyCommand: () => void;
		onContinue: () => void;
	}

	let {
		invitation,
		bundle,
		filename,
		nowMs,
		copied,
		onDownload,
		onCopyCommand,
		onContinue
	}: Props = $props();

	const command = $derived(bundleInstallCommand(filename));
	const serverFingerprint = $derived(formatSha256Fingerprint(bundle.ca_fingerprint_sha256));
	const nodeCaFingerprint = $derived(formatSha256Fingerprint(bundle.node_ca_fingerprint_sha256));
</script>

<div class="bundle-panel" data-testid="join-bundle-panel">
	<div
		class="flex items-start gap-2 rounded-xs border border-warning/50 bg-warning/5 px-3 py-2 text-xs text-(--shell-text)"
		role="note"
	>
		<ShieldAlert size={16} class="mt-0.5 shrink-0 text-warning" aria-hidden="true" />
		<div>
			<strong>Shown once — the control plane cannot show this bundle again.</strong>
			<p class="m-0 mt-1 text-(--shell-text-muted)">
				Downloading writes the bundle to your browser's download folder. Move it to the new host,
				set mode 0600, delete it after enrollment, and never paste it into chat, tickets, or logs.
			</p>
		</div>
	</div>

	<dl class="bundle-facts">
		<div>
			<dt>Host ID</dt>
			<dd>{invitation.node_id}</dd>
		</div>
		<div>
			<dt>Advertise address</dt>
			<dd>{bundle.expected_advertise_addr}</dd>
		</div>
		<div>
			<dt>Bundle</dt>
			<dd>{filename}</dd>
		</div>
		<div>
			<dt>Invitation</dt>
			<dd aria-live="polite">{formatEnrollmentCountdown(invitation.expires_at, nowMs)}</dd>
		</div>
		<div class="bundle-fingerprint">
			<dt>Control-plane server CA SHA-256 (compare out of band)</dt>
			<dd><code>{serverFingerprint}</code></dd>
		</div>
		<div class="bundle-fingerprint">
			<dt>Node CA SHA-256</dt>
			<dd><code>{nodeCaFingerprint}</code></dd>
		</div>
	</dl>

	<div class="bundle-command">
		<p class="m-0 text-xs font-medium text-(--shell-text-muted)">
			After copying the bundle to the fresh host, run:
		</p>
		<div class="flex flex-wrap items-center gap-2">
			<code class="bundle-command-code" data-testid="join-bundle-command">{command}</code>
			<Button variant="secondary" size="sm" onclick={onCopyCommand}>
				<Copy size={14} aria-hidden="true" />
				{copied ? 'Copied' : 'Copy command'}
			</Button>
		</div>
	</div>

	<p class="m-0 text-xs text-(--shell-text-muted)">
		The joined host runs with the WebUI console disabled/unavailable until per-node console trust is
		configured. Adding this host does not restart or reconfigure existing cluster services.
	</p>

	<div class="flex flex-wrap justify-end gap-2">
		<Button variant="primary" onclick={onDownload}>
			<Download size={14} aria-hidden="true" />
			Download join bundle
		</Button>
		<Button variant="secondary" onclick={onContinue}>
			I saved it — wait for host
		</Button>
	</div>
</div>

<style>
	.bundle-panel {
		display: flex;
		flex-direction: column;
		gap: 0.85rem;
	}
	.bundle-facts {
		display: grid;
		gap: 0.45rem;
		margin: 0;
	}
	.bundle-facts div {
		display: grid;
		grid-template-columns: minmax(8rem, 14rem) 1fr;
		gap: 0.5rem;
		align-items: baseline;
	}
	.bundle-facts dt {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.bundle-facts dd {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
		overflow-wrap: anywhere;
	}
	.bundle-fingerprint code {
		font-size: var(--chv-text-xs);
	}
	.bundle-command {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.6rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface-muted);
	}
	.bundle-command-code {
		flex: 1 1 18rem;
		font-size: var(--chv-text-xs);
		overflow-wrap: anywhere;
	}
	@media (max-width: 520px) {
		.bundle-facts div {
			grid-template-columns: 1fr;
			gap: 0.15rem;
		}
	}
</style>
