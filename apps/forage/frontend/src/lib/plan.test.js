import { describe, expect, it } from "vitest";
import { parsePlan } from "./plan.js";
import CASES from "./plan-cases.json";

describe("parsePlan, on the cases shared with forage-ui's plan.rs", () => {
  it.each(CASES.map((c) => [c.name, c]))("%s", (_, c) => {
    const parsed = parsePlan(c.text);
    expect(parsed.summary).toBe(c.summary);
    expect(parsed.body).toBe(c.body ?? c.text);
  });

  it("folds many lines and oversize single lines", () => {
    const fortyLines = "refresh\n".repeat(40);
    expect(parsePlan(fortyLines).long).toBe(false);
    expect(parsePlan(fortyLines + "\n").long).toBe(true);
    const fullLine = "🌱".repeat(2048);
    expect(parsePlan(fullLine).long).toBe(false);
    expect(parsePlan(fullLine + "x").long).toBe(true);
  });
});
