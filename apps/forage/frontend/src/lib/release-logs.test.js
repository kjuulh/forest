import { describe, it, expect } from "vitest";
import { addLine, addStatus, createLog, groupsOf, hasOutput, label, result } from "./release-logs.js";

function planThenApply() {
  const log = createLog();
  addStatus(log, { destination: "iam-core", stage_id: "plan-iam-core", status: "SUCCEEDED" });
  addStatus(log, { destination: "iam-core", stage_id: "deploy-iam-core", status: "SUCCEEDED" });
  addLine(log, { destination: "iam-core", stage_id: "plan-iam-core", line: "Plan: 2 to add, 18 to change, 1 to destroy." });
  addLine(log, { destination: "iam-core", stage_id: "deploy-iam-core", line: "forest: applying the plan approved in this release's plan stage" });
  addLine(log, { destination: "iam-core", stage_id: "deploy-iam-core", line: "Apply complete! Resources: 2 added, 18 changed, 1 destroyed." });
  return log;
}

describe("release logs are kept per stage", () => {
  it("keeps a destination's plan and apply apart, in the order they first appear", () => {
    const log = planThenApply();
    expect(log.groups.map((g) => [g.stage, g.destination, g.lines.length])).toEqual([
      ["plan-iam-core", "iam-core", 2],
      ["deploy-iam-core", "iam-core", 3],
    ]);
    expect(groupsOf(log, "deploy-iam-core").map((g) => g.stage)).toEqual(["deploy-iam-core"]);
    expect(groupsOf(log, null)).toHaveLength(2);
  });

  it("names a tab by its stage, and by the destination too when a stage has several", () => {
    const log = planThenApply();
    expect(log.groups.map((g) => label(g, log.groups))).toEqual(["plan-iam-core", "deploy-iam-core"]);
    addLine(log, { destination: "prod-us", stage_id: "deploy-prod", line: "a" });
    addLine(log, { destination: "prod-eu", stage_id: "deploy-prod", line: "b" });
    expect(log.groups.slice(2).map((g) => label(g, log.groups))).toEqual([
      "deploy-prod · prod-us",
      "deploy-prod · prod-eu",
    ]);
  });

  it("falls back to one tab per destination for a server that sends no stage", () => {
    const log = createLog();
    addLine(log, { destination: "dev", line: "a" });
    addLine(log, { destination: "dev", line: "b", channel: "stderr" });
    addStatus(log, { destination: "dev", status: "RUNNING" });
    expect(log.groups).toHaveLength(1);
    expect(label(log.groups[0], log.groups)).toBe("dev");
    expect(log.groups[0].lines.map((l) => l.channel)).toEqual(["stdout", "stderr", "status"]);
  });
});

describe("a stage's result line", () => {
  it("is the last result OpenTofu printed for that stage", () => {
    const log = planThenApply();
    expect(result(groupsOf(log, "deploy-iam-core"))).toBe(
      "Apply complete! Resources: 2 added, 18 changed, 1 destroyed.",
    );
    expect(result(groupsOf(log, "plan-iam-core"))).toBeNull();
  });

  it("ignores stderr and text that only contains the phrase", () => {
    const log = createLog();
    addLine(log, { destination: "d", stage_id: "s", line: "Apply complete! Resources: 1 added.", channel: "stderr" });
    addLine(log, { destination: "d", stage_id: "s", line: "echo Apply complete! Resources: 9 added." });
    expect(result(log.groups)).toBeNull();
    addLine(log, { destination: "d", stage_id: "s", line: "No changes. Your infrastructure matches the configuration." });
    expect(result(log.groups)).toBe("No changes. Your infrastructure matches the configuration.");
  });

  it("does not count a status marker as output", () => {
    const log = createLog();
    addStatus(log, { destination: "d", stage_id: "s", status: "QUEUED" });
    expect(hasOutput(log.groups)).toBe(false);
    addLine(log, { destination: "d", stage_id: "s", line: "x" });
    expect(hasOutput(log.groups)).toBe(true);
  });
});
