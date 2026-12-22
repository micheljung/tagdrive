<script lang="ts">
  import { bytes, ratio } from '../lib/format';
  let { used, quota, compact = false }: { used: number; quota: number; compact?: boolean } = $props();
  const r = $derived(ratio(used, quota));
</script>

<div class={["usage", { compact }]} data-testid="usage">
  <div class={["bar", { warn: r >= 0.8 && r < 0.95, full: r >= 0.95 }]}
    role="meter" aria-valuemin={0} aria-valuemax={quota} aria-valuenow={used} aria-label="Storage used">
    <i style:width="{Math.max(r * 100, used > 0 ? 1.5 : 0)}%"></i>
  </div>
  <span class="num text" data-testid="usage-text"><b>{bytes(used)}</b> of {bytes(quota)} used</span>
</div>

<style>
  .usage {
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  .text {
    font-size: 12px;
    color: var(--muted);
    white-space: nowrap;
  }
  .text b {
    color: var(--ink-2);
    font-weight: 620;
  }
  .compact {
    gap: 4px;
  }
</style>
