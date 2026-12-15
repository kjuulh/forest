<script>
  import { tick } from "svelte";
  import { countTone, parsePlan, refreshToggleLabel } from "./lib/plan.js";

  let { text = "", label = "Plan output" } = $props();

  let plan = $derived(parsePlan(text));
  let showRefresh = $state(false);
  let expanded = $state(false);
  let copied = $state(false);
  let box;
  let pre;
  let toggle;

  async function setExpanded(next) {
    expanded = next;
    await tick();
    (next ? pre : toggle)?.focus();
  }

  function onKeydown(event) {
    if (!expanded) return;
    if (event.key === "Escape") {
      event.preventDefault();
      setExpanded(false);
    } else if (event.key === "Tab") {
      const focusable = [...box.querySelectorAll("button, input, [tabindex='0']")];
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const inside = box.contains(document.activeElement);
      if (event.shiftKey && (!inside || document.activeElement === first)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (!inside || document.activeElement === last)) {
        event.preventDefault();
        first.focus();
      }
    }
  }

  async function copy() {
    if (!navigator.clipboard) return;
    await navigator.clipboard.writeText(text);
    copied = true;
    setTimeout(() => (copied = false), 1500);
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if expanded}
  <button type="button" class="pv-backdrop" tabindex="-1" aria-label="Exit full screen" onclick={() => setExpanded(false)}></button>
{/if}
<div
  class="pv"
  class:pv-expanded={expanded}
  bind:this={box}
  role={expanded ? "dialog" : "group"}
  aria-modal={expanded ? "true" : undefined}
  aria-label={label}
>
  <div class="pv-bar">
    {#if plan.summaries.length > 0}
      <div class="pv-summary" data-plan-summary>
        {#each plan.summaries as summary, i (i)}
          <p>
            {#if summary.root}<span class="pv-root">{summary.root}</span>{/if}
            {#if summary.counts.length === 0}
              <span class="pv-none">No changes.</span>
            {:else}
              <span class="pv-muted">Plan:</span>
              {#each summary.counts as count, j (j)}
                {#if j > 0}<span class="pv-muted">,</span>{/if}
                <span class="pv-count" data-plan-action={count.action} data-tone={countTone(count)}>{count.count} to {count.action}</span>
              {/each}
            {/if}
          </p>
        {/each}
      </div>
    {/if}
    <div class="pv-controls">
      {#if plan.refreshLines > 0}
        <label class="pv-control">
          <input type="checkbox" data-plan-refresh-toggle bind:checked={showRefresh} />
          {refreshToggleLabel(plan.refreshLines)}
        </label>
      {/if}
      <button type="button" class="pv-control" onclick={copy}>{copied ? "Copied!" : "Copy"}</button>
      <button
        type="button"
        class="pv-control"
        data-plan-expand
        aria-expanded={expanded}
        bind:this={toggle}
        onclick={() => setExpanded(!expanded)}
      >{expanded ? "Exit full screen" : "Full screen"}</button>
    </div>
  </div>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <pre bind:this={pre} tabindex="0" aria-label={label}>{#each plan.segments as segment, i (i)}{#if !segment.refresh || showRefresh}<span data-plan-refresh={segment.refresh ? "" : undefined}>{segment.text}</span>{/if}{/each}</pre>
</div>

<style>
  .pv {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
  }

  .pv-backdrop {
    position: fixed;
    inset: 0;
    z-index: 50;
    padding: 0;
    border: 0;
    background: rgb(0 0 0 / 0.55);
    cursor: default;
  }

  .pv-expanded {
    position: fixed;
    inset: 1.5rem;
    z-index: 51;
  }

  @media (max-width: 39.999rem) {
    .pv-expanded {
      inset: 0;
      border-radius: 0;
    }
  }

  :global(html:has(.pv-expanded)) {
    overflow: hidden;
  }

  .pv-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: 6px 16px;
    padding: 6px 11px;
    border-bottom: 1px solid var(--line);
    font-size: 11.5px;
  }

  .pv-summary p {
    margin: 0;
    overflow-wrap: anywhere;
  }

  .pv-root {
    margin-right: 6px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    color: var(--ink-faint);
  }

  .pv-muted { color: var(--ink-faint); }
  .pv-none { font-weight: 600; color: var(--ink-soft); }

  .pv-count { font-weight: 600; }
  .pv-count[data-tone="none"] { font-weight: 400; color: var(--ink-faint); }
  .pv-count[data-tone="other"] { color: var(--ink); }
  .pv-count[data-tone="destroy"] { color: var(--sig-fail); }
  .pv-count[data-tone="change"] { color: var(--sig-attn); }
  .pv-count[data-tone="add"] { color: var(--sig-ok); }
  .pv-count[data-tone="import"] { color: var(--sig-run); }

  .pv-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
    margin-left: auto;
  }

  .pv-control {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 0;
    border: 0;
    background: none;
    font: inherit;
    color: var(--ink-soft);
    cursor: pointer;
  }

  .pv-control:hover { color: var(--ink); }

  pre {
    flex: 1 1 auto;
    min-height: 0;
    margin: 0;
    padding: 9px 11px;
    max-height: 60vh;
    overflow: auto;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 11.5px;
    line-height: 1.55;
    color: var(--ink-soft);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .pv-expanded pre { max-height: none; }
</style>
