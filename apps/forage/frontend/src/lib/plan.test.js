import { describe, expect, it } from "vitest";
import { countTone, parsePlan, refreshToggleLabel } from "./plan.js";
import CASES from "./plan-cases.json";

describe("parsePlan, on the cases shared with forage-ui's plan.rs", () => {
  it.each(CASES.map((c) => [c.name, c]))("%s", (_, c) => {
    const parsed = parsePlan(c.text);
    expect(
      parsed.summaries.map(({ root, counts }) => ({
        root,
        counts: counts.map((n) => ({ ...n, tone: countTone(n) })),
      })),
    ).toEqual(c.summaries);
    expect(parsed.refreshLines).toBe(c.refresh_lines);
    expect(parsed.segments.map((s) => s.text).join("")).toBe(c.text);
    if (c.segments) expect(parsed.segments).toEqual(c.segments);
  });
});

describe("the refresh toggle", () => {
  it("counts its lines", () => {
    expect(refreshToggleLabel(5)).toBe("Show 5 refresh lines");
    expect(refreshToggleLabel(1)).toBe("Show 1 refresh line");
  });
});
