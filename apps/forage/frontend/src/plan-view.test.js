// @vitest-environment happy-dom
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { byKey } from "./lib/fixtures.js";

const PLAN =
  "aws_s3_bucket.logs: Refreshing state... [id=logs]\n" +
  "data.aws_iam_policy.read: Reading...\n" +
  "data.aws_iam_policy.read: Read complete after 0s [id=arn]\n" +
  "\n  # aws_s3_bucket.old will be destroyed\n" +
  '  - resource "aws_s3_bucket" "old" {}\n' +
  "\nPlan: 0 to add, 1 to change, 1 to destroy.\n";

beforeAll(() => {
  globalThis.EventSource = class {
    addEventListener() {}
    close() {}
  };
  new Function(readFileSync(join(process.cwd(), "../static/js/components/forage-components.js"), "utf8"))();
});

afterEach(() => {
  document.body.innerHTML = "";
});

async function openPlan(planOutput) {
  const release = { ...byKey("awaiting-plan").release, created_at: new Date().toISOString() };
  globalThis.fetch = vi.fn(async (url) => {
    const body = String(url).includes("/output")
      ? { status: "AWAITING_APPROVAL", plan_output: planOutput, outputs: [] }
      : { lanes: [{ name: "dev" }, { name: "prod" }], timeline: [{ kind: "release", release }] };
    return new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } });
  });
  const el = document.createElement("release-timeline");
  el.setAttribute("org", "acme");
  el.setAttribute("project", "awaiting-plan");
  el.setAttribute("csrf", "token");
  document.body.appendChild(el);
  const view = await vi.waitFor(() => {
    const b = [...el.querySelectorAll("button")].find((x) => x.textContent.trim() === "View plan");
    if (!b) throw new Error("no View plan button");
    return b;
  });
  view.click();
  return vi.waitFor(() => {
    const out = el.querySelector(".rt-plan-output");
    if (!out) throw new Error("plan not shown");
    return out;
  });
}

const key = (k) => {
  const event = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true });
  (document.activeElement || document.body).dispatchEvent(event);
  return event;
};

describe("the timeline's plan view", () => {
  it("pins the plan's summary above it, one colour per action", async () => {
    const out = await openPlan(PLAN);
    const counts = [...out.querySelectorAll("[data-plan-summary] [data-plan-action]")];
    expect(counts.map((c) => [c.textContent, c.dataset.tone])).toEqual([
      ["0 to add", "none"],
      ["1 to change", "change"],
      ["1 to destroy", "destroy"],
    ]);
  });

  it("shows nothing extra when the plan has no summary", async () => {
    const out = await openPlan("Error: Invalid reference\n");
    expect(out.querySelector("[data-plan-summary]")).toBeNull();
    expect(out.querySelector("pre").textContent).toBe("Error: Invalid reference\n");
  });

  it("hides refresh lines until asked, and copies the whole plan", async () => {
    const out = await openPlan(PLAN);
    const pre = out.querySelector("pre");
    expect(pre.textContent).not.toContain("Refreshing state");
    expect(pre.textContent.startsWith("  # aws_s3_bucket.old will be destroyed")).toBe(true);
    const toggle = out.querySelector("[data-plan-refresh-toggle]");
    expect(toggle.parentElement.textContent.trim()).toBe("Show 3 refresh lines");
    toggle.click();
    await vi.waitFor(() => expect(pre.textContent).toBe(PLAN));

    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    toggle.click();
    [...out.querySelectorAll("button")].find((b) => b.textContent === "Copy").click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(PLAN));
  });

  it("goes full screen and closes on Esc, returning focus to the toggle", async () => {
    const out = await openPlan(PLAN);
    const toggle = out.querySelector("[data-plan-expand]");
    const box = toggle.closest(".pv");
    toggle.click();
    await vi.waitFor(() => expect(box.classList.contains("pv-expanded")).toBe(true));
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(box.getAttribute("role")).toBe("dialog");
    await vi.waitFor(() => expect(document.activeElement).toBe(box.querySelector("pre")));

    expect(key("Escape").defaultPrevented).toBe(true);
    await vi.waitFor(() => expect(box.classList.contains("pv-expanded")).toBe(false));
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(box.getAttribute("role")).toBe("group");
    await vi.waitFor(() => expect(document.activeElement).toBe(toggle));
  });

  it("closes when the backdrop is clicked", async () => {
    const out = await openPlan(PLAN);
    const toggle = out.querySelector("[data-plan-expand]");
    const box = toggle.closest(".pv");
    expect(out.querySelector(".pv-backdrop")).toBeNull();
    toggle.click();
    const backdrop = await vi.waitFor(() => {
      const b = out.querySelector(".pv-backdrop");
      if (!b) throw new Error("no backdrop");
      return b;
    });
    backdrop.click();
    await vi.waitFor(() => expect(box.classList.contains("pv-expanded")).toBe(false));
    expect(out.querySelector(".pv-backdrop")).toBeNull();
    await vi.waitFor(() => expect(document.activeElement).toBe(toggle));
  });
});
