<script>
  import { Activity } from 'lucide-svelte';
  
  // Props
  let { vms = { total: 0, running: 0, stopped: 0, error: 0 } } = $props();
  
  // Calculate percentages for visualization
  let runningPercent = $derived(vms.total > 0 ? (vms.running / vms.total) * 100 : 0);
  let stoppedPercent = $derived(vms.total > 0 ? (vms.stopped / vms.total) * 100 : 0);
  let errorPercent = $derived(vms.total > 0 ? (vms.error / vms.total) * 100 : 0);
</script>

<div class="bg-(--shell-surface) rounded-lg border border-(--shell-line) p-6">
  <h2 class="text-lg font-semibold text-(--shell-text) mb-4 flex items-center gap-2">
    <Activity size={20} class="text-(--shell-text-muted)" />
    Instance state
  </h2>
  
  <div class="space-y-6">
    <div>
      <h3 class="text-sm font-medium text-(--shell-text-secondary) mb-3">Observed state distribution</h3>
      <div class="h-4 bg-(--shell-surface-muted) rounded-full overflow-hidden flex">
        {#if runningPercent > 0}
          <div class="h-full bg-success transition-all duration-500" style="width: {runningPercent}%" title="Running: {vms.running}"></div>
        {/if}
        {#if stoppedPercent > 0}
          <div class="h-full bg-(--shell-text-muted) transition-all duration-500" style="width: {stoppedPercent}%" title="Stopped: {vms.stopped}"></div>
        {/if}
        {#if errorPercent > 0}
          <div class="h-full bg-danger transition-all duration-500" style="width: {errorPercent}%" title="Error: {vms.error}"></div>
        {/if}
      </div>
      <div class="flex flex-wrap gap-4 mt-3">
        <div class="flex items-center gap-2">
          <div class="w-3 h-3 rounded-full bg-success"></div>
          <span class="text-sm text-(--shell-text-secondary)">Running ({vms.running})</span>
        </div>
        <div class="flex items-center gap-2">
          <div class="w-3 h-3 rounded-full bg-(--shell-text-muted)"></div>
          <span class="text-sm text-(--shell-text-secondary)">Stopped ({vms.stopped})</span>
        </div>
        {#if vms.error > 0}
          <div class="flex items-center gap-2">
            <div class="w-3 h-3 rounded-full bg-danger"></div>
            <span class="text-sm text-(--shell-text-secondary)">Error ({vms.error})</span>
          </div>
        {/if}
      </div>
    </div>

    <div class="border-t border-(--shell-line) pt-4">
      <h3 class="text-sm font-medium text-(--shell-text-secondary) mb-3">Quick stats</h3>
      <div class="grid grid-cols-3 gap-4 text-center">
        <div class="p-3 bg-(--color-success-light) rounded-lg">
          <div class="text-2xl font-semibold text-success">{vms.running}</div>
          <div class="text-xs text-(--color-success-dark) mt-1">Running</div>
        </div>
        <div class="p-3 bg-(--shell-surface-muted) rounded-lg">
          <div class="text-2xl font-semibold text-(--shell-text-secondary)">{vms.stopped}</div>
          <div class="text-xs text-(--shell-text-secondary) mt-1">Stopped</div>
        </div>
        <div class="p-3 bg-(--shell-surface-muted) rounded-lg">
          <div class="text-2xl font-semibold text-(--shell-text)">{vms.total}</div>
          <div class="text-xs text-(--shell-text-secondary) mt-1">Total</div>
        </div>
      </div>
    </div>
    <p class="text-xs text-(--shell-text-muted)">
      Counts reflect observed power state only. vCPUs and allocated memory are the instance's requested configuration.
    </p>
  </div>
</div>
