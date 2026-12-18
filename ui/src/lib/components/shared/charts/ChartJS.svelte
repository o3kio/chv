<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import type { Chart, ChartData, ChartOptions } from 'chart.js';
  import {
    Chart as ChartJS,
    CategoryScale,
    LinearScale,
    PointElement,
    LineElement,
    BarElement,
    Title,
    Tooltip,
    Legend,
    Filler,
    LineController,
    BarController
  } from 'chart.js';
  import { buildChartOptions, resolveChartData } from './chart-theme.ts';

  // Register Chart.js components
  ChartJS.register(
    CategoryScale,
    LinearScale,
    PointElement,
    LineElement,
    BarElement,
    Title,
    Tooltip,
    Legend,
    Filler,
    LineController,
    BarController
  );

  interface Props {
    type: 'line' | 'bar';
    data: ChartData;
    options?: ChartOptions;
    height?: number;
  }

  let { type, data, options = {}, height = 300 }: Props = $props();

  let canvas: HTMLCanvasElement;
  let chart: Chart | null = null;
  let themeObserver: MutationObserver | null = null;

  function resolvedOptions() {
    return buildChartOptions(options as Record<string, unknown>) as ChartOptions;
  }

  function refreshTheme() {
    if (!chart) return;
    chart.data = resolveChartData(data as never) as ChartData;
    chart.options = resolvedOptions();
    chart.update('none');
  }

  onMount(() => {
    if (!canvas) return;

    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    chart = new ChartJS(ctx, {
      type,
      data: resolveChartData(data as never) as ChartData,
      options: resolvedOptions()
    });

    themeObserver = new MutationObserver(() => refreshTheme());
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme']
    });
  });

  // Update chart when data changes
  $effect(() => {
    const nextData = data;
    const nextOptions = options;
    if (chart) {
      chart.data = resolveChartData(nextData as never) as ChartData;
      chart.options = buildChartOptions(nextOptions as Record<string, unknown>) as ChartOptions;
      chart.update('active');
    }
  });

  onDestroy(() => {
    themeObserver?.disconnect();
    themeObserver = null;
    if (chart) {
      chart.destroy();
      chart = null;
    }
  });
</script>

<div class="chart-container" style="height: {height}px;">
  <canvas bind:this={canvas} aria-label="Chart"></canvas>
</div>

<style>
  .chart-container {
    position: relative;
    width: 100%;
  }
</style>
