<script lang="ts">
  import { Copy } from 'lucide-svelte';
  import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
  import type { VMTemplate, CloudInitTemplate, Image } from '#lib/api/types.ts';
  import type { PrerequisiteStatus } from '#lib/webui/vm-provisioning.ts';

  type Column = { key: string; label: string; align?: 'left' | 'right' | 'center' };

  interface Props {
    activeTab: 'vm' | 'cloudinit';
    vmTemplatesStatus: PrerequisiteStatus;
    vmTemplatesError: string;
    cloudInitTemplatesStatus: PrerequisiteStatus;
    cloudInitTemplatesError: string;
    vmTemplates: VMTemplate[];
    cloudInitTemplates: CloudInitTemplate[];
    images: Image[];
    vmColumns: Column[];
    ciColumns: Column[];
    cloneTemplate: (template: VMTemplate) => void;
    onRetryVMTemplates: () => void;
    onRetryCloudInitTemplates: () => void;
  }

  let {
    activeTab,
    vmTemplatesStatus,
    vmTemplatesError,
    cloudInitTemplatesStatus,
    cloudInitTemplatesError,
    vmTemplates,
    cloudInitTemplates,
    images,
    vmColumns,
    ciColumns,
    cloneTemplate,
    onRetryVMTemplates,
    onRetryCloudInitTemplates
  }: Props = $props();
</script>

<section class="inventory-table-area">
  {#if activeTab === 'vm'}
    {#if (vmTemplatesStatus === 'idle' || vmTemplatesStatus === 'loading') && vmTemplates.length === 0}
      <div class="skeleton-table"></div>
    {:else}
      {#if vmTemplatesStatus === 'error'}
        <div class="mb-2 rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
          <p>Instance templates could not be loaded: {vmTemplatesError || 'request failed'}</p>
          <button type="button" class="mt-1 text-xs underline" onclick={onRetryVMTemplates}>
            Retry instance templates
          </button>
        </div>
      {/if}
      {#if vmTemplatesStatus !== 'error' || vmTemplates.length > 0}
        <InventoryTable columns={vmColumns} rows={vmTemplates.map(t => ({
          ...t,
          resources: `${t.vcpu} vCPU / ${t.memory_mb}MB`,
          image_name: images.find(i => i.id === t.image_id)?.name || t.image_id
        }))}>
          {#snippet cell({ column, row })}
             {#if column.key === 'name'}
               <span class="blueprint-name">{row.name}</span>
             {:else if column.key === '_actions'}
               <div class="row-ops">
                  <button type="button" class="op-btn" onclick={() => cloneTemplate(row)} title="Create instance from template" aria-label="Clone template {row.name}"><Copy size={12} /></button>
               </div>
             {:else}
               <span class="cell-text">{(row as Record<string, unknown>)[column.key]}</span>
             {/if}
          {/snippet}
        </InventoryTable>
      {/if}
    {/if}
  {:else}
    {#if (cloudInitTemplatesStatus === 'idle' || cloudInitTemplatesStatus === 'loading') && cloudInitTemplates.length === 0}
      <div class="skeleton-table"></div>
    {:else}
      {#if cloudInitTemplatesStatus === 'error'}
        <div class="mb-2 rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
          <p>Cloud-init scripts could not be loaded: {cloudInitTemplatesError || 'request failed'}</p>
          <button type="button" class="mt-1 text-xs underline" onclick={onRetryCloudInitTemplates}>
            Retry cloud-init scripts
          </button>
        </div>
      {/if}
      {#if cloudInitTemplatesStatus !== 'error' || cloudInitTemplates.length > 0}
        <InventoryTable columns={ciColumns} rows={cloudInitTemplates.map(t => ({
          ...t,
          variables: t.variables?.join(', ') || 'NONE'
        }))}>
           {#snippet cell({ column, row })}
             {#if column.key === 'name'}
               <span class="blueprint-name">{row.name}</span>
             {:else}
               <span class="cell-text">{(row as Record<string, unknown>)[column.key]}</span>
             {/if}
           {/snippet}
        </InventoryTable>
      {/if}
    {/if}
  {/if}
</section>

<style>
  .blueprint-name {
    font-weight: 700;
    color: var(--chv-color-neutral-900);
  }

  .row-ops {
    display: flex;
    gap: 0.25rem;
  }

  .op-btn {
    width: 24px;
    height: 24px;
    display: grid;
    place-items: center;
    border-radius: 4px;
    color: var(--chv-color-neutral-500);
    transition: all 0.1s ease;
  }

  .op-btn:hover {
    background: var(--bg-surface-muted);
    color: var(--color-primary);
  }
</style>
