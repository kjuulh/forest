---
type: Decision
title: Forage dark mode remaps every chromatic palette shade
description: In dark mode forage redefines shades 50–300 and 600–950 of every chromatic Tailwind hue as one lightness ladder, so a light-mode colour class always has a readable dark counterpart; 400 and 500 stay as they are, and surfaces with a fixed colour use literal colours.
resource: https://github.com/understory-io/forest/blob/main/apps/forage/static/css/input.css
tags: [forage, ui, css]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-12T14:39:48Z }
---

Forage themes on `prefers-color-scheme` alone. Pages use ordinary Tailwind colour classes (`bg-blue-50 text-blue-700`), and `static/css/input.css` redefines the palette's CSS variables inside its dark-mode block. That block used to redefine only the shades someone had needed: `violet-100` but not `violet-700`, no `-50` shade of blue, purple or amber, and nothing for cyan, emerald, indigo or sky. Every shade it missed kept its light value on a near-black page. On 2026-12-12 the release page showed this as light pastel branch, source and author chips, a cream "awaiting plan approval" row, and a `data-dev` badge of dark violet on black.

Dark mode now redefines every chromatic hue Tailwind ships (red through rose) on one ladder:

| Shade | Lightness | Chroma (× the hue's 500 chroma) | Used for |
|---|---|---|---|
| 50 | 20% | 0.18 | tinted surfaces |
| 100 | 24% | 0.25 | badge backgrounds |
| 200 | 30% | 0.33 | tinted borders |
| 300 | 42% | 0.55 | stronger borders |
| 600 | 66% | 0.85 | text, solid buttons |
| 700 | 74% | 0.72 | badge and status text |
| 800 | 80% | 0.60 | badge text |
| 900 | 86% | 0.42 | text on tinted surfaces |
| 950 | 91% | 0.25 | text |

Each shade keeps Tailwind's hue angle for that shade. Shades 400 and 500 are mid-tones that read on both backgrounds and keep their Tailwind values (apart from the existing `amber-400` override). Gray, white and black keep their hand-tuned values. A pair that works in light mode (light background, dark text of the same hue) therefore stays a pair in dark mode, which is why forage needs no `dark:` variants.

Two rules follow for components:

- Colours go through the palette variables. The Svelte custom elements read them too: custom properties inherit into shadow roots, so `SpecViewer` and `ReleaseLogs` use `var(--color-gray-200, #e5e7eb)` with the old literal as a fallback. `ReleaseTimeline` keeps its own signal variables, which already have dark values.
- A surface whose colour does not change with the theme (the always-dark code blocks, Slack's brand tile) uses literal colours for the text on it too. `text-white` there would follow the palette and turn near-black in dark mode.
- A brand colour has no palette shade to follow. Where one sits on a theme surface (the Slack icon on the account page), it carries a `dark:` literal next to it; this is the only use of `dark:` in forage.

Light mode is unchanged: the ladder applies only inside the dark-mode block. Before-and-after screenshots of the release page, other pages and a sampler of every tone class used were compared pixel by pixel in light mode; the only differences were the version chip, which no longer wraps, and the runtime load-time footer.
