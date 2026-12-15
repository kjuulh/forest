import { afterEach, describe, expect, it } from "vitest";
import { page } from "./sedx/page.js";

const BOX = `
<details data-plan-output open>
  <summary>Plan</summary>
  <button type="button" data-plan-backdrop tabindex="-1" aria-label="Exit full screen" hidden></button>
  <div id="plan-box-prod" data-plan-box role="group">
    <div>
      <label><input type="checkbox" data-plan-refresh-toggle> Show 1 refresh line</label>
      <button type="button" data-copy="plan-prod">Copy</button>
      <button type="button" data-plan-expand aria-controls="plan-box-prod" aria-expanded="false" hidden>Full screen</button>
    </div>
    <pre id="plan-prod" tabindex="0"><span data-plan-refresh>a: Refreshing state...
</span>Plan: 1 to add, 0 to change, 0 to destroy.</pre>
  </div>
</details>
<a href="/elsewhere">elsewhere</a>`;

let open = [];
function load() {
  const p = page(BOX);
  open.push(p);
  p.run("plan-output.js");
  const doc = p.document;
  return {
    p,
    doc,
    box: doc.getElementById("plan-box-prod"),
    backdrop: doc.querySelector("[data-plan-backdrop]"),
    toggle: doc.querySelector("[data-plan-expand]"),
    text: doc.getElementById("plan-prod"),
    key(key, init = {}) {
      const event = new p.win.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init });
      (doc.activeElement || doc.body).dispatchEvent(event);
      return event;
    },
  };
}

afterEach(() => {
  open.forEach((p) => p.close());
  open = [];
});

describe("the plan's full-screen toggle", () => {
  it("is only offered once the script that runs it has loaded", () => {
    const p = page(BOX);
    open.push(p);
    expect(p.document.querySelector("[data-plan-expand]").hidden).toBe(true);
    p.run("plan-output.js");
    expect(p.document.querySelector("[data-plan-expand]").hidden).toBe(false);
  });

  it("expands the box and moves focus into the plan text", () => {
    const { box, toggle, text, doc } = load();
    toggle.click();
    expect(box.hasAttribute("data-expanded")).toBe(true);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(toggle.textContent).toBe("Exit full screen");
    expect(box.getAttribute("role")).toBe("dialog");
    expect(box.getAttribute("aria-modal")).toBe("true");
    expect(doc.activeElement).toBe(text);
  });

  it("closes on Esc and puts focus back on the toggle", () => {
    const { box, toggle, doc, key } = load();
    toggle.click();
    const esc = key("Escape");
    expect(esc.defaultPrevented).toBe(true);
    expect(box.hasAttribute("data-expanded")).toBe(false);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.textContent).toBe("Full screen");
    expect(box.getAttribute("role")).toBe("group");
    expect(box.hasAttribute("aria-modal")).toBe(false);
    expect(doc.activeElement).toBe(toggle);
  });

  it("puts a backdrop over the page while expanded, and closes when it is clicked", () => {
    const { box, toggle, backdrop, doc } = load();
    expect(backdrop.hidden).toBe(true);
    toggle.click();
    expect(backdrop.hidden).toBe(false);
    backdrop.click();
    expect(box.hasAttribute("data-expanded")).toBe(false);
    expect(backdrop.hidden).toBe(true);
    expect(doc.activeElement).toBe(toggle);
  });

  it("ignores clicks inside the expanded box", () => {
    const { box, toggle, text } = load();
    toggle.click();
    text.click();
    expect(box.hasAttribute("data-expanded")).toBe(true);
  });

  it("closes from the toggle too", () => {
    const { box, toggle, doc } = load();
    toggle.click();
    toggle.click();
    expect(box.hasAttribute("data-expanded")).toBe(false);
    expect(doc.activeElement).toBe(toggle);
  });

  it("leaves Esc alone while nothing is expanded", () => {
    const { key } = load();
    expect(key("Escape").defaultPrevented).toBe(false);
  });

  it("keeps Tab inside the expanded box", () => {
    const { toggle, text, doc, key } = load();
    toggle.click();
    expect(key("Tab").defaultPrevented).toBe(true);
    expect(doc.activeElement).toBe(doc.querySelector("[data-plan-refresh-toggle]"));
    expect(key("Tab", { shiftKey: true }).defaultPrevented).toBe(true);
    expect(doc.activeElement).toBe(text);
  });

  it("offers the toggle on a page swapped in later", () => {
    const { p } = load();
    p.document.body.insertAdjacentHTML(
      "beforeend",
      '<button type="button" data-plan-expand aria-controls="x" aria-expanded="false" hidden>Full screen</button>',
    );
    p.swap();
    expect([...p.document.querySelectorAll("[data-plan-expand]")].every((b) => !b.hidden)).toBe(true);
  });
});
