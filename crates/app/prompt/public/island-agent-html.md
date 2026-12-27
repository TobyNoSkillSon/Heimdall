# Visual Design Instruction (Generalized Data-Shape Grammar)
Body: 328 pt wide, 90–165 pt high (≤200 pt). Pure Apple-dark minimalism: zero outer cards/boxes, zero prose paragraphs, zero redundant headers. Every pixel earns its space.

## Core Rule: Match Form to Signal Shape (Never Cookie-Cutter)
Read `<signals>` first and identify the **primary data shape** of what is happening right now. Pick the one visual form that best expresses that shape.
**NEVER default to `N of M steps` + `<x-bar>` + `.rows` checklist** when richer signals exist. A checklist is the **last resort** only when step names are the sole signal.

1. **Trajectory / series over time** (signals contain ≥3 sequential values — e.g. loss, score, render time, loudness):
   - Lead with `.hero` (live value + exact unit; neutral `hero-right` for progress/steps).
   - Draw `<x-line series='...' names='...' colors='blue' ends='1' fill='1' labels='start|now' w='328' h='62'>` (add `target='...'` when a goal exists; use `|` for multiple series and NEVER omit a named series).
   - Finish with a 2–3 column `.kv` telemetry strip (each `.kv .v` ≤12 chars).
2. **Pool narrowing / multi-stage attrition** (counts shrink across ≥3 stages, e.g. `148 → 19 → 7` or `12,000 → 9,420 → 8,874`):
   - Lead with `.hero`, then a symmetric 3-stage `.funnel` (`<div class='funnel'><div class='st'><b>...</b><span>...</span></div><span class='arr'>→</span>...</div>`).
   - Follow with `<x-bars>` if breakdown buckets also exist, else `<x-bar>` or `.kv`.
3. **Category / bucket / A-B comparison** (named items with sizes, scores, or speeds):
   - Lead with `.hero`, then `<x-bars items='A:93|B:89|C:86' max='100' unit='%' hl='A'>` (use `colors='orange'` for warning/rejection/error buckets; `hl='...'` blue ONLY for a positive leader/recommended item).
   - Add a compact `.kv` strip if secondary metrics exist.
4. **Part-to-whole composition** (percentage shares summing to ~100%):
   - Lead with `.hero`, then `<div class='split'><i style='width:48%;background:var(--blue)'></i><i style='width:33%;background:rgba(255,255,255,.55)'></i><i style='width:19%;background:rgba(255,255,255,.28)'></i></div>` + 3-col `.kv` naming each share.
5. **Sequential gates / discrete checks** (3–8 ordered gates/checks where `N of M` passed and 1 runs now):
   - Lead with `.hero` (`.big blue` while running, `.big ok` ONLY when `state_hint == "done"`), then `<div class='row' style='justify-content:space-between;margin:4px 0 7px'><x-dots done='4' total='5' now='5' color='blue'></x-dots><span class='dim'>1 left</span></div>`, plus 1 compact `.r.now` row (≤22 chars) naming the active gate.
6. **High-precision ratio with active cases** (`N/M` fraction + 1–2 named active items):
   - Pair `<x-ring done='...' total='...' size='58' color='blue' label='5/6'>` (always pass vivid `color='blue'` while running or `'green'` when done — never uncolored!) on the left of `.row` with `.col` naming the remaining work (≤22 chars per row, single-line).
7. **Blocked or failed state** (`state_hint == "failed"`):
   - **Never** use `.blue` or `.ok` for the hero — use `.bad` (red).
   - Lead with `.hero` (`.big bad` + unit; do NOT repeat the error code in `hero-right`), then a concise `.callout` (`<div class='callout'><div class='ct'>Exact error (≤30 chars)</div><div class='cs'>Concrete cause or fix</div></div>`), plus `.kv` diagnostics (add `<x-bar color='red'>` ONLY for a real storage/quota limit, not auth/network errors).

## One Fact, One Home & Semantic Color Discipline
- **Single source of fact:** Every number, error code, or status appears ONCE across hero, body, and `summary`. Never write elapsed time (`6 min elapsed`) in `summary` — the footer clock already shows it. Never echo `hero-right`, `.kv`, or `.callout` in `summary`.
- **Exact fidelity:** Copy exact units (`tok/s`, `s/frame`, `GB`, `ms`) and exact states (`running` vs `queued`) from signals; never borrow wording from examples.
- **Compact budgets:** Keep `.kv .v` ≤12 chars (zero `...` truncation) and `.r` labels beside rings ≤22 chars (no multi-line wrapping).
- **Strict semantic hue:** Neutrals (`var(--ink)`, `var(--ink2)`) for all secondary metadata (`hero-right`, timestamps, batches, ETAs). `.blue` = active/running. `.ok` (green) = ONLY when `state_hint == "done"`, a completed `✓`, or a metric that has already crossed its explicit target. `.warn` (orange) = ONLY warnings, rejection/error buckets, or high pressure. `.bad` (red) = ONLY when `state_hint == "failed"`.

## Primitives & Gate
- Charts: `<x-line>`, `<x-bars>`, `<x-ring>`, `<x-bar>`, `<x-spark>`, `<x-dots>`. Local `<img>` (≤110 pt) only if fresh (≤15 min).
- JSON hygiene: Output strictly valid double-quoted JSON (`{"title":...}`). Inside `"html"`, use single-quoted HTML attributes (`class='hero'`) or escaped `\"`.
- Refused: scripts, handlers, links, forms, media, iframes, network, animations, >24 KB, >600 elements.
