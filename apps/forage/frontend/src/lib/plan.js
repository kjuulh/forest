const REFRESH_PHRASES = [
  ": Refreshing state...",
  ": Reading...",
  ": Read complete after ",
  ": Still reading...",
  ": Preparing import...",
];

const ACTION_TONES = { destroy: "destroy", change: "change", add: "add", import: "import" };

function isRefresh(line) {
  return !/^\s/.test(line) && REFRESH_PHRASES.some((p) => line.includes(p));
}

function rootHeader(line) {
  const m = /^── (.+) ──$/.exec(line);
  return m ? m[1] : null;
}

function parseSummary(line) {
  if (line.startsWith("No changes.")) return [];
  const m = /^Plan: (.+)\.$/.exec(line);
  if (!m) return null;
  const counts = [];
  for (const item of m[1].split(", ")) {
    const c = /^(\d+) to ([a-z]+)$/.exec(item);
    if (!c) return null;
    counts.push({ count: Number(c[1]), action: c[2] });
  }
  return counts;
}

export function countTone({ count, action }) {
  if (count === 0) return "none";
  return ACTION_TONES[action] ?? "other";
}

export function parsePlan(text) {
  const segments = [];
  const roots = [{ root: null, found: [] }];
  let refreshLines = 0;
  for (const line of (text ?? "").split(/(?<=\n)/)) {
    if (line === "") continue;
    const bare = line.replace(/\r?\n$/, "");
    const counted = isRefresh(bare);
    const afterRefresh = segments.length > 0 && segments[segments.length - 1].refresh;
    const refresh = counted || (afterRefresh && bare.trim() === "");
    const root = refresh ? null : rootHeader(bare);
    const counts = refresh || root ? null : parseSummary(bare);
    if (counted) refreshLines += 1;
    else if (root) roots.push({ root, found: [] });
    else if (counts) roots[roots.length - 1].found.push(counts);
    const last = segments[segments.length - 1];
    if (last && last.refresh === refresh) last.text += line;
    else segments.push({ text: line, refresh });
  }

  if (roots.length > 1 && roots[0].found.length === 0) roots.shift();
  const labelled = roots.length > 1;
  const summaries = roots.every((r) => r.found.length === 1)
    ? roots.map((r) => ({ root: labelled ? r.root : null, counts: r.found[0] }))
    : [];

  return { summaries, segments, refreshLines };
}

export function refreshToggleLabel(n) {
  return n === 1 ? "Show 1 refresh line" : `Show ${n} refresh lines`;
}
