const RESULT = /^(Apply complete! Resources: .+|Destroy complete! Resources: .+|No changes\. .+)$/;

export function createLog() {
  return { groups: [], index: new Map() };
}

function group(log, stage, destination) {
  const key = `${stage ?? ""}\u0000${destination}`;
  let found = log.index.get(key);
  if (!found) {
    found = { key, stage: stage || null, destination, lines: [] };
    log.index.set(key, found);
    log.groups.push(found);
  }
  return found;
}

export function addLine(log, data) {
  group(log, data.stage_id, data.destination || "unknown").lines.push({
    line: data.line,
    timestamp: data.timestamp,
    channel: data.channel || "stdout",
  });
}

export function addStatus(log, data) {
  group(log, data.stage_id, data.destination || "unknown").lines.push({
    line: `── ${data.status} ──`,
    timestamp: "",
    channel: "status",
  });
}

export function groupsOf(log, stage) {
  return stage ? log.groups.filter((g) => g.stage === stage) : log.groups;
}

export function label(shown, all) {
  if (!shown.stage) return shown.destination;
  const alone = all.filter((g) => g.stage === shown.stage).length === 1;
  return alone ? shown.stage : `${shown.stage} · ${shown.destination}`;
}

export function result(groups) {
  for (const g of [...groups].reverse()) {
    for (let i = g.lines.length - 1; i >= 0; i--) {
      const entry = g.lines[i];
      if (entry.channel === "stdout" && RESULT.test(entry.line)) return entry.line;
    }
  }
  return null;
}

export function hasOutput(groups) {
  return groups.some((g) => g.lines.some((entry) => entry.channel !== "status"));
}
