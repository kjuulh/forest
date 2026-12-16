import core from "highlight.js/lib/core";

const hljs = core.newInstance();
const header = /^ {2}# .+ will be .+/;
const addition = /^ {2,}\+ .*/;
const removal = /^ {2,}- .*/;
const change = /^ {2,}(?:~|-\/\+|\+\/-) .*/;

hljs.registerLanguage("opentofu-plan", () => ({
  contains: [
    { scope: "section", match: header },
    { scope: "addition", match: addition },
    { scope: "deletion", match: removal },
    { scope: "change", match: change },
  ],
}));

export function highlightPlan(text) {
  return hljs.highlight(text, { language: "opentofu-plan" }).value;
}

export function highlightPlanLine(text) {
  return header.test(text) || addition.test(text) || removal.test(text) || change.test(text)
    ? highlightPlan(text)
    : null;
}
