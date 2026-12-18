<script lang="ts">
  import { page } from '$app/state';
</script>

<div class="flex min-h-[60vh] items-center justify-center p-8">
  <div class="text-center max-w-md">
    <h1 class="text-(length:--chv-text-3xl) font-semibold text-(--content-text) mb-2">
      {page.status}
    </h1>
    <p class="text-(--content-muted) text-(length:--chv-text-base)">
      {page.error?.message ?? 'An unexpected error occurred.'}
    </p>
    <a href="/" class="inline-block mt-6 px-4 py-2 rounded-lg bg-(--action-primary-bg) text-(--action-primary-text) hover:bg-(--action-primary-bg-hover) transition-colors">
      Return home
    </a>
  </div>
</div>
