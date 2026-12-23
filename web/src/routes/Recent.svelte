<script lang="ts">
  import { untrack } from 'svelte';
  import { api, describe } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { locationOf, type Ancestor } from '../lib/search';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import NodeList from '../components/NodeList.svelte';

  // The 100 most recently modified files, wherever they live.
  const LIMIT = 100;

  let nodes = $state<NodeSnapshot[]>([]);
  let ancestors = $state<Map<string, Ancestor>>(new Map());
  let loading = $state(true);
  let failed = $state<string | null>(null);
  let seq = 0;

  async function load(quiet = false) {
    if (quiet && loading) quiet = false;
    const mine = ++seq;
    if (!quiet) {
      loading = true;
      failed = null;
    }
    try {
      const page = await api.search({ sort: 'modified', type: 'file', limit: LIMIT });
      if (mine !== seq) return;
      nodes = page.items;
      ancestors = new Map(page.ancestors.map((a) => [a.id, a]));
      failed = null;
    } catch (e) {
      if (mine === seq && !quiet) failed = describe(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  $effect(() => {
    void load();
  });

  let lastLive = live.version;
  $effect(() => {
    const v = live.version;
    if (v !== lastLive) {
      lastLive = v;
      untrack(() => void load(true));
    }
  });

  const reload = () => void load(true);
  const locate = (n: NodeSnapshot) => locationOf(n.parent_id, ancestors);
</script>

<div class="page-head">
  <h1>Recent</h1>
</div>

<div class="card">
  {#if failed}
    <div class="empty"><Icon name="alert" size={28} /><strong>Couldn’t load recent files</strong>{failed}</div>
  {:else if loading && nodes.length === 0}
    <div class="empty">Loading…</div>
  {:else}
    <NodeList bind:nodes {reload} {locate} order={{ key: 'modified' }}>
      {#snippet empty()}
        <div class="empty">
          <Icon name="clock" size={28} />
          <strong>No recent files</strong>
          Files you upload or change show up here.
        </div>
      {/snippet}
    </NodeList>
  {/if}
</div>
