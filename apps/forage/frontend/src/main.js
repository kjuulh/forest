import "./ReleaseTimeline.svelte";
import "./ReleaseLogs.svelte";
import "./SpecViewer.svelte";
import { highlightPlan } from "./lib/plan-highlight.js";

const highlighted = new WeakSet();

function highlightReleasePlans() {
  for (const code of document.querySelectorAll("[data-plan-box] pre > code")) {
    if (highlighted.has(code)) continue;
    code.innerHTML = highlightPlan(code.textContent);
    highlighted.add(code);
  }
}

highlightReleasePlans();
document.addEventListener("sedx:load", highlightReleasePlans);
