// @vitest-environment happy-dom
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { byKey } from "./lib/fixtures.js";

const SUMMARY = "Plan: 0 to add, 1 to change, 1 to destroy; 0 to forget, 1 to replace.";
const NATIVE_PLAN =
  "aws_s3_bucket.logs: Refreshing state... [id=logs]\n" +
  "data.aws_iam_policy.read: Reading...\n" +
  "data.aws_iam_policy.read: Read complete after 0s [id=arn]\n" +
  "\n  # aws_s3_bucket.old will be destroyed\n" +
  '  - resource "aws_s3_bucket" "old" {}\n' +
  '  + output = "<img src=x>"\n' +
  '  ~ old = "a" -> "b"\n' +
  "\nPlan: 0 to add, 1 to change, 1 to destroy.\n";
const PLAN = `${SUMMARY}\n\n${NATIVE_PLAN}`;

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
  it("highlights one summary above short plans without rewriting the native output", async () => {
    const out = await openPlan(PLAN);
    const summaries = out.querySelectorAll("[data-plan-summary]");
    expect([...summaries].map((s) => s.textContent)).toEqual([SUMMARY]);
    expect(out.querySelector("[data-plan-output]").open).toBe(true);
    expect(out.querySelector("pre").textContent).toBe(NATIVE_PLAN);
    expect(out.querySelector(".hljs-section").textContent).toBe("  # aws_s3_bucket.old will be destroyed");
    expect(out.querySelector(".hljs-deletion").textContent).toBe('  - resource "aws_s3_bucket" "old" {}');
    expect(out.querySelector(".hljs-addition").textContent).toBe('  + output = "<img src=x>"');
    expect(out.querySelector(".hljs-change").textContent).toBe('  ~ old = "a" -> "b"');
    expect(out.querySelector("pre img")).toBeNull();
  });

  it("folds long output but shows the summary and a link to the release logs", async () => {
    const body = "data.example: Reading...\n".repeat(41);
    const out = await openPlan(`${SUMMARY}\n\n${body}`);
    const details = out.querySelector("[data-plan-output]");
    expect(details.open).toBe(false);
    expect(details.contains(out.querySelector("[data-plan-summary]"))).toBe(false);
    expect(out.querySelector("a").getAttribute("href")).toBe(
      "/orgs/acme/projects/awaiting-plan/releases/awaiting-plan#logs",
    );
    expect(details.contains(out.querySelector("a"))).toBe(false);
    expect(details.querySelector("pre").textContent).toBe(body);
  });

  it("shows nothing extra when the plan has no summary", async () => {
    const text = "\nError: Invalid reference\n\n  on main.tf line 3:\n";
    const out = await openPlan(text);
    expect(out.querySelector("[data-plan-summary]")).toBeNull();
    expect(out.querySelector("pre").textContent).toBe(text);
  });

  it("copies native text with the refresh lines and without the display highlight", async () => {
    const out = await openPlan(PLAN);
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    [...out.querySelectorAll("button")].find((b) => b.textContent === "Copy").click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(NATIVE_PLAN));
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
