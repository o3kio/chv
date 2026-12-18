<script lang="ts">
  interface Props {
    label: string;
  }

  let { label }: Props = $props();

  const tone = $derived.by(() => {
    const val = label.toLowerCase();
    switch (val) {
      case 'ready':
      case 'running':
      case 'active':
      case 'succeeded':
        return 'state-badge--healthy';
      case 'degraded':
      case 'warning':
      case 'starting':
      case 'stopping':
      case 'importing':
      case 'provisioning':
      case 'prepared':
        return 'state-badge--warning';
      case 'error':
      case 'failed':
      case 'missing_prerequisites':
      case 'drift_detected':
        return 'state-badge--failed';
      default:
        return 'state-badge--neutral';
    }
  });

  const transitioning = $derived(['starting', 'stopping', 'importing', 'provisioning'].includes(label.toLowerCase()));
</script>

<span class={`state-badge inline-flex items-center gap-1.5 border px-2.5 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wider ${tone}`}>
  <span class={`status-dot w-1.5 h-1.5 rounded-full ${transitioning ? 'animate-pulse' : ''}`} style="background-color: currentColor"></span>
  {label.replaceAll('_', ' ')}
</span>

<style>
  .state-badge {
    transition: all 0.3s ease;
  }
  
  .state-badge--healthy {
    background-color: var(--status-healthy-bg);
    color: var(--status-healthy-text);
    border-color: var(--status-healthy-border);
  }
  .state-badge--warning {
    background-color: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-border);
  }
  .state-badge--failed {
    background-color: var(--status-failed-bg);
    color: var(--status-failed-text);
    border-color: var(--status-failed-border);
  }
  .state-badge--neutral {
    background-color: var(--status-unknown-bg);
    color: var(--status-unknown-text);
    border-color: var(--status-unknown-border);
  }
</style>

