<script lang="ts">
  import type { LabelSnapshot } from '../lib/types';
  let { label }: { label: LabelSnapshot } = $props();
</script>

<span class="chip" style:--c={label.color ?? 'var(--muted)'} title={label.name}><span>{label.name}</span></span>
