const SUMMARY = /^Plan: \d+ to add, \d+ to change, \d+ to destroy; \d+ to forget, \d+ to replace\.\n\n/;

function isLong(body) {
  if (body.length > 4096) return true;
  let end = -1;
  for (let lines = 0; lines < 40; lines += 1) {
    end = body.indexOf("\n", end + 1);
    if (end === -1) return false;
  }
  return end < body.length - 1;
}

export function parsePlan(text) {
  const prefix = SUMMARY.exec(text)?.[0];
  const summary = prefix?.slice(0, -2) ?? null;
  const body = prefix ? text.slice(prefix.length) : text;
  return { summary, body, long: isLong(body) };
}
