<script>
  import { tick } from "svelte";
  import { parsePlan } from "./lib/plan.js";
  import { highlightPlan } from "./lib/plan-highlight.js";

  let { text, label = "Plan output", logsHref } = $props();

  let plan = $derived(parsePlan(text));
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
      const focusable = box.querySelectorAll("button, [tabindex='0']");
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
    await navigator.clipboard.writeText(plan.body);
    copied = true;
    setTimeout(() => (copied = false), 1500);
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if plan.summary}
  <p class="pv-summary" data-plan-summary>{plan.summary}</p>
{/if}
{#if plan.long}
  <a class="pv-logs" href={logsHref}>View full logs</a>
{/if}
{#if expanded}
  <button type="button" class="pv-backdrop" tabindex="-1" aria-label="Exit full screen" onclick={() => setExpanded(false)}></button>
{/if}
<details data-plan-output open={!plan.long}>
  <summary>Plan</summary>
  <div
    class="pv"
    class:pv-expanded={expanded}
    bind:this={box}
    role={expanded ? "dialog" : "group"}
    aria-modal={expanded ? "true" : undefined}
    aria-label={label}
  >
    <div class="pv-bar">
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
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre bind:this={pre} tabindex="0" aria-label={label}>{@html highlightPlan(plan.body)}</pre>
  </div>
</details>

<style>
  summary {
    color: var(--ink-soft);
    cursor: pointer;
    margin-bottom: 4px;
  }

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
    justify-content: flex-end;
    gap: 12px;
    padding: 6px 11px;
    border-bottom: 1px solid var(--line);
    font-size: 11.5px;
  }

  .pv-summary {
    margin: 0 0 4px;
    overflow-wrap: anywhere;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-weight: 600;
  }

  .pv-logs { text-decoration: underline; }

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
    white-space: pre;
  }

  .pv-expanded pre { max-height: none; }
</style>
