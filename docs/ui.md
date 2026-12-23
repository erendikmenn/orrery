# orrery UI plan

**Status: a plan, partly built.** Everything below is work to do unless this table
says it is built. As each part lands, its commit updates this table and the
[architecture status table](architecture.md#implementation-status).

| Part | Status |
| --- | --- |
| Generated API types and their staleness check ([section 3.2](#32-generated-types)) | Built |
| Colour, type and breakpoint tokens with the contrast test ([sections 2.2 to 2.4](#22-colour-tokens)) | Built |
| Theme rule, the script that applies it before first paint, and the Settings control ([section 2.8](#28-theme-selection)) | Built |
| Typed API client, key storage, sign-in, error mapping and read retries ([sections 4.2 to 4.6](#42-authentication-with-an-api-key)) | Built, with polling and the JSON tokenizer of section 4.7 |
| Value formats, status words, the orbit mark and `StateView` ([sections 2.4](#24-type), [2.7](#27-status-words) and [6](#6-shared-states)) | Built |
| Shell and sign-in ([section 7.1](#71-shell-and-sign-in)): every route of section 7, sidebar, switcher, not-found and error pages, the dev proxy | Built |
| `DataTable` on TanStack Table and Virtual ([section 2.5](#25-layout)) | Built |
| Traces and the runs view ([section 7.3](#73-traces)), with its time range control, polling and bulk actions: Select, Add to dataset, Add to review queue | Built |
| Workspace settings ([section 7.8](#78-workspace-settings)) | Built: General, API keys, Provider credentials, Feedback keys, Model prices, Jobs and the page of one job |
| Projects ([section 7.2](#72-projects)): the list, search, create, edit and delete | Built |
| Trace detail ([section 7.4](#74-trace-detail)): tree and waterfall, step detail, feedback, the actions, running spans and the Web Worker, with the JSON viewer of [section 4.7](#47-payloads-numbers-and-text); a step changed and the agent run again from it, beside the original | Built |
| Threads ([section 7.5](#75-threads)): the list with search and range, and a thread's page with its summary, turns, feedback and review-queue action | Built |
| Stats ([section 7.6](#76-stats)): the totals, the charts on one time axis with the reader of one interval, and the feedback tables | Built |
| Feedback ([section 7.7](#77-feedback)): the project list with its key and source filters, one entry with its edit and delete, and the add and edit form the step panel and the thread page share | Built |
| Datasets ([section 7.9](#79-datasets)): datasets, examples, versions, tags, import, the example editor | Built |
| Evaluators ([section 7.10](#710-evaluators)): the list, the judge and code form, saving as a revision, reading earlier revisions, the rules of an evaluator, delete, and the test action | Built |
| Rules ([section 7.11](#711-rules)): the list, the form with the Traces filter fields, a rule's page with its statistics, backfill, edit and delete | Built |
| Experiments ([section 7.12](#712-experiments)): the list with its dataset filter, the form that starts one on orrery's runner, an experiment's page with its progress, per-example results, cancel, retry and delete | Built |
| Comparison ([section 7.13](#713-comparison)): the band of aggregates, one row per example with outputs and scores against the baseline, picking and removing experiments | Built |
| Review queues ([section 7.14](#714-review-queues)): the list, a queue's counts, rubric and items, the form with its rubric from feedback configs, editing, removing items, deleting, and the review loop with reserve, score, skip, copy to a dataset and renew | Built |
| Serving the assets from the binary ([section 5](#5-serving-the-assets)) | Built |

This document is what the UI is built from. It extends
[architecture section 12](architecture.md#12-ui-architecture), and section 11
below lists where it differs from that section. The API contract is
[`api/openapi.yaml`](../api/openapi.yaml), which wins over this document if the
two disagree.

## Contents

1. [Scope](#1-scope)
2. [Design rules](#2-design-rules)
3. [Stack and code layout](#3-stack-and-code-layout)
4. [Talking to the API](#4-talking-to-the-api)
5. [Serving the assets](#5-serving-the-assets)
6. [Shared states](#6-shared-states)
7. [Screens, in build order](#7-screens-in-build-order)
8. [Traces without a root](#8-traces-without-a-root)
9. [Gaps](#9-gaps)
10. [Operation coverage](#10-operation-coverage)
11. [Differences from architecture section 12](#11-differences-from-architecture-section-12)
12. [Definition of done](#12-definition-of-done)

## 1. Scope

The UI covers the V1 product of [AGENTS.md](../AGENTS.md): tracing (projects,
traces, trace tree and waterfall, step detail, threads, stats), feedback,
datasets, experiments and comparison, evaluators and rules, annotation queues,
and workspace settings with API keys and provider credentials.

The stack is fixed: React 19, TypeScript, Vite, TanStack Router, Query, Table and
Virtual, Tailwind CSS v4, API types generated from `api/openapi.yaml`, and built
assets served by the Rust binary. There is no Node server.

Only `/api/v1` is used. The UI never calls the worker API, so `leaseJobs`,
`heartbeatJob`, `completeJob`, `failJob` and `proxyChatCompletion` are out of
scope. Interface language is English.

## 2. Design rules

orrery has two looks of the same screens: **paper**, a light blue theme and the
default, and **night**, its dark counterpart.

### 2.1 Principles

- Light blue surfaces on a white panel.
- **Two colours carry meaning.** `mark`, a blue, says "you are here" or "press this":
  the current nav item, a main action, the focus ring.
  `accent`, a red, says "look here": an error, or something that needs attention. A
  view with nothing wrong shows no `accent`. Neither is decoration, and neither says
  anything that a word beside it does not.
- Sans for text. Mono for data: tokens, durations, costs, ids, payloads.
- Few borders. Spacing and surface tone separate things; a line is the exception.
- A pale sidebar, so the content leads.
- No icon where a word is clearer. Controls are labelled with words.
- No scroll animation, gradients, neon, glass, or shadows for decoration. Motion says
  something: which way the work went, while a trace is played back.
- The orbit motif appears only in the logo and the loading state.
- Dense but calm: rows are compact in type and 44 px tall.

### 2.2 Colour tokens

| Token | Use | Paper | Night |
| --- | --- | --- | --- |
| `bg` | Page | `#F3F8FD` | `#101C29` |
| `panel` | Step detail, playback bar, a step of the flow, input fill, text on `mark` | `#FFFFFF` | `#152435` |
| `side` | Sidebar | `#E6F0FA` | `#0C1621` |
| `ink` | Text | `#14273A` | `#E6EFF8` |
| `muted` | Secondary text, labels, placeholders, form control borders | `#4A6076` | `#9DB2C7` |
| `line` | The few separating lines | `#D3E2F0` | `#23384D` |
| `hover` | Hovered row or control | `#E3EEF9` | `#1B2D41` |
| `sel` | Selected row, current nav item | `#D3E5F7` | `#213B57` |
| `bar` | Waterfall bars, lines of the flow, chart marks | `#7DB1E1` | `#4E7EAD` |
| `mark` | "You are here", the moment being played, main action, focus ring | `#14609F` | `#8CC4F8` |
| `wash` | Behind `mark` text | `#DCEBFA` | `#1A3653` |
| `accent` | "Look here" | `#B3261E` | `#FF9A8A` |
| `soft` | Behind `accent` text | `#FCE9E7` | `#40242A` |

These are CSS custom properties in `ui/src/design/tokens.css`, exposed to Tailwind v4
through `@theme`, which also removes Tailwind's own palette. No other colour may
appear in component code, and a unit test scans the source for one.

### 2.3 Contrast

WCAG 2 ratios of these tokens, computed from the values above. Text must reach
4.5:1 on every surface it sits on.

| Text on | `bg` | `panel` | `side` | `hover` | `sel` | `wash` | `soft` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Paper `ink` | 14.23 | 15.21 | 13.18 | 12.94 | 11.82 | 12.53 | 13.00 |
| Paper `muted` | 6.09 | 6.51 | 5.64 | 5.54 | 5.06 | 5.36 | 5.56 |
| Paper `accent` | 6.12 | 6.54 | 5.67 | 5.56 | 5.08 | 5.39 | 5.59 |
| Paper `mark` | 6.14 | 6.56 | 5.68 | 5.58 | 5.09 | 5.40 | 5.60 |
| Night `ink` | 14.81 | 13.53 | 15.68 | 12.06 | 9.88 | 10.65 | 12.01 |
| Night `muted` | 7.89 | 7.21 | 8.35 | 6.42 | 5.27 | 5.67 | 6.40 |
| Night `accent` | 8.39 | 7.67 | 8.89 | 6.84 | 5.60 | 6.04 | 6.81 |
| Night `mark` | 9.32 | 8.51 | 9.86 | 7.59 | 6.22 | 6.70 | 7.56 |

Every pair passes in both themes, and a unit test fails on any that does not. **A
selected row whose text is accent still uses `soft` instead of `sel`**, so a failure
keeps its own ground when it is the row being read.

One control is filled: the submit button of a form, `panel` text on `mark` (`.solid` in
`ui/src/index.css`), at 6.56 on paper and 8.51 at night. Other main actions are words in
`mark`.

**Form control borders.** The border of an input or select is what shows where the
control is, so it needs 3:1 against the colours beside it (WCAG 2.1 success criterion
1.4.11, non-text contrast): its own `panel` fill and the surface it sits on. It uses
`muted`, an existing token, at these ratios from the same formula:

| `muted` border on | `bg` | `panel` | `side` | `hover` | `sel` | `wash` | `soft` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Paper | 6.09 | 6.51 | 5.64 | 5.54 | 5.06 | 5.36 | 5.56 |
| Night | 7.89 | 7.21 | 8.35 | 6.42 | 5.27 | 5.67 | 6.40 |

Of the tokens that draw lines, bars and secondary text, only `muted` passes on every
surface in both themes. Lowest and highest ratio over the seven surfaces:

| Border candidate | Paper | Night |
| --- | --- | --- |
| `muted` | 5.06 to 6.51 | 5.27 to 8.35 |
| `bar` | 1.76 to 2.27 | 2.69 to 4.26 |
| `line` | 1.03 to 1.32 | 1.03 to 1.51 |

`ink`, `accent` and `mark` also reach 3:1 everywhere, but `ink` is the colour of text,
`accent` marks a failure and `mark` where the reader is, so none draws a control. The
token test computes this table and pins it, and a scan of the source holds every border
drawn all round, which only a control has, to `muted`.

`bar` and `line` stay below 3:1 on paper (`bar` on `bg` is 2.13, `line` on `bg` is
1.24). Nothing may depend on them alone: every bar has its duration as text beside
it, `line` only separates, and every input has a label.

### 2.4 Type

Two CSS variables hold the stacks, so a later font change is one line each:

```css
--font-sans: "Inter", ui-sans-serif, system-ui, sans-serif;
--font-mono: "JetBrains Mono", ui-monospace, monospace;
```

Inter and JetBrains Mono are self-hosted under the SIL Open Font License, the one
licence exception the UI has
([ADR 0032](adr/0032-inter-and-jetbrains-mono-under-the-ofl.md)).
`ui/src/design/fonts.css` declares them from the packages' own WOFF2 files, which the
build puts under `/assets` with hashed names. Only the weights the design uses are
bundled: Inter 400, 500 and 600, and JetBrains Mono 400, each in the Latin and Latin
Extended subsets, so eight files of 7 to 37 KB. A browser fetches a subset only when the
page has a character in its range. Nothing comes from another origin, and the content
security policy of [section 5](#5-serving-the-assets) is unchanged. The system stack
stands in until a font has loaded (`font-display: swap`) and for a character neither
subset has. Mono text has no ligatures, so `!=` or `->` in a payload reads as sent.

The OFL text of each font, unchanged from its package, and a NOTICE ship in
`ui/public/fonts` and are served at `/fonts/OFL-Inter.txt`,
`/fonts/OFL-JetBrains-Mono.txt` and `/fonts/NOTICE.txt`. The token test holds the
licence files equal to the packages' and the NOTICE to the installed versions, so an
upgrade that changes either fails until they are updated.

| Role | Size / weight |
| --- | --- |
| Body | 13 px, 400, line height 1.45 |
| Page title | 14 px, 600 |
| Panel title, wordmark | 15 px, 600 (wordmark tracking -0.01em); the token is `--text-heading`, since a size named `panel` would also set the colour |
| Labels, column heads, panel section heads | 12 px, `muted` (section heads 500) |
| Mono data | 12 px; payload blocks at line height 1.55 |
| Waterfall axis | 11 px mono |

Formats: duration `8.42 s`, tokens `3,118`, cost `$0.0021`, relative time
`2 min ago` inside a `<time>` carrying the absolute value. A missing value is `-`.
Null is never drawn as 0: the contract uses null for unknown, for cost in
particular.

### 2.5 Layout

- **Frame.** A flex row that wraps. Sidebar `flex: 1 1 200px` on `side`, padding
  16 px 10 px. Main area `flex: 999 1 560px`, `min-width: 0`.
- **Sidebar.** Logo and wordmark, then nav items: 44 px tall, radius 6 px, padding
  0 10 px, `muted` text. The current item is `mark`, 500, on `sel`. At the bottom,
  12 px `muted`: workspace name, then project name.
- **Nav.** Project group: Traces, Threads, Stats, Feedback. Workspace group:
  Datasets, Experiments, Evaluators, Review queues, Settings.
- **Page header.** Padding 12 px 20 px, gap 10 px, one bottom border in `line`:
  title, an optional attention word in accent, and a search input pushed right
  (44 px tall, `flex: 0 1 280px`, minimum 180 px, `panel` fill, `muted` border).
- **Tables.** Grid rows, 44 px minimum, padding 0 12 px, gap 12 px, radius 6 px,
  hover on `hover`. Column heads 12 px `muted`, padding 8 px 12 px. Numbers right
  aligned in mono. The wrapper scrolls on its own, so a wide table never scrolls
  the page. No zebra stripes and no row borders.
- **Vertical reach.** `main` scrolls when its content outgrows the window, and a table
  keeps at least 256 px of height, so what sits above it, such as an open Filters
  panel, stays reachable at any window height and zoom.
- **Table markup.** `DataTable` (`ui/src/design/data-table.tsx`) uses `div`s with the
  roles `table`, `rowgroup`, `row`, `columnheader` and `cell`, and only the rows in view
  exist. It is not a `<table>`, because virtualized rows sit at absolute positions, and
  in one Chromium profile `<tr>` elements laid out that way cost about ten times the
  style work per frame of fast scrolling, 52 ms against 4 ms on `div`s. That profile's
  log was not kept.

  The figures here are indicative, not a guarantee. They come from a throwaway harness
  that is not in this repository, and no test guards them. It renders `DataTable` alone,
  not the Traces page with its query, with 100,000 rows preloaded, in headless Chromium
  on a shared arm64 server, at 1360 px and 390 px. At a load average of 9 to 13, over
  three runs: 40 or 41 rows in the DOM; 120 px per frame scrolls at 16.7 ms p50, with at
  most 1 of 598 frames over 33 ms; 4,000 px per frame, like dragging the scrollbar, at
  16.7 ms p50 and 33 ms p95; and appending a page costs 42 to 96 ms, because the row
  model is rebuilt. An earlier run at a load average of 22 had 8 of 598 frames over
  33 ms, a p95 of 50 ms when scrolling fast, and appends of 83 to 180 ms.
- **Traces grid.** `minmax(180px, 2fr) 90px 90px 100px 90px 80px 80px`, minimum width
  742 px.
- **Steps grid.** `210px minmax(0, 1fr) 64px`, minimum width 540 px. Indent 16 px
  per depth, capped at 120 px so a deep name keeps room; `aria-level` keeps the true
  depth. Bars 10 px tall, radius 3 px, positioned in percent of the trace
  duration, in `bar`, or in `accent` for an error.
- **Trace page.** Two columns: what moves, `flex: 999 1 520px`, beside the detail panel
  `flex: 1 1 340px` on `panel`, padding 20 px, gap 16 px. The first stacks the flow, as
  tall as its picture and at most 60% of the window, the playback bar on `panel`, and the
  steps, which take the rest and at least 256 px. When the columns do not fit, the
  panel wraps below, and the steps keep 55% of the window's height however long the panel
  is, so a step scrolled into view stays there.
- **Flow.** Cards of 200 px by 96 px, radius 8 px, a ring of 1 px in `line`: `panel` for a
  step, `wash` for the request, the answer and what runs at the moment on show, `soft` for
  a failure, `bg` for what has not started. A step with steps inside is a box on `side`
  around them, every second level on `bg`. Lines are 1.5 px in `bar`, `line` where nothing
  has gone yet. The step being read, or the moment being played, has a ring of 2 px in
  `mark`. The picture shrinks to 85% by itself; Fit in view shrinks it further, at the
  reader's word, because its text is then small.
- **Detail panel.** Title and kind; three-column facts (Duration, Tokens, Model);
  an error block when there is one (`soft`, accent mono text, radius 6 px, padding
  10 px 12 px); then Input, Output and Feedback.
- **Phone width.** Below 760 px the sidebar collapses to a row with the logo and a
  button labelled Menu, so nine nav rows do not push the content down. No
  horizontal page scroll at 360 px. A gutter of at least 16 px.

### 2.6 Interaction and accessibility

- Touch targets at least 44 px.
- Everything is keyboard reachable, with a visible focus ring: 2 px solid `mark`,
  offset -2 px, on `:focus-visible`.
- Rows that open something are real links, so they can open in a new tab and are
  shareable. The other values of a row sit above its link, so a tooltip shows and text
  can be selected, and a click on one still opens the row unless it ended a selection.
  Toggles use `aria-pressed`.
- What changes without focus moving reaches a screen reader: errors use `role=alert`,
  and a list's count sits in a live region that is always on the page.
- A pressed toggle shows it with a fill and an underline, never colour alone. Errors
  only fills with `soft`, the ground of `accent`.
- A Skip to content link comes first, visible only on focus, and lands on the page's
  `h1`.
- A change of path moves focus to the new page's `h1`, which is also how a screen
  reader hears that the page changed. A change of search params leaves focus alone, and
  so does opening the app, until the first click or key.
- A control that goes away once pressed hands focus to a control that stays, and a
  form that applies keeps focus where it was. Traces: Clear filters and Show 30 days
  go to the Filters button, Refresh to the table. Try again, gone once its read
  succeeds, hands focus to the page's `h1`, or to the screen's nearest control that
  stays: on Threads, the table, Load more turns or Add feedback.
- A control that waits for a write is `aria-disabled`, never `disabled`, which would
  drop its focus to the body. It looks idle, ignores a press, and a live region beside
  it says "Sending ...". Projects: Try again hands focus to the form's submit button.
- The step tree is a `treegrid`: Up and Down move, PageUp and PageDown move a screenful,
  Left and Right collapse and expand, Enter selects. A selected step also updates the
  URL. A virtualized list keeps the element holding the focus in the page however far
  it scrolls.
- Status is always a word, never colour alone.
- Three things move, and all of them stop under `prefers-reduced-motion`: the loading
  animation, leaving a static logo and the word Loading; the line of the flow the work goes
  along at the moment being played, whose dashes run; and the flow itself, which glides to
  the step on show and jumps there instead. Playing a trace back only ever starts on a
  press, and each moment is also told in words.
- Links in running text are `ink` and underlined, not accent, because a link is
  not an error.

### 2.7 Status words

| API value | Shown as | Colour |
| --- | --- | --- |
| `success` | ok | `muted` |
| `pending` | running | `muted` |
| `error` | error | `accent`, 500 |
| `zombie` | zombie (reserved, not produced in v1) | `accent`, 500 |
| null (a rootless trace, [section 8](#8-traces-without-a-root)) | unknown | `muted` |

Open enumerations (`run_type`, `JobKind`, `EvaluatorKind`, target kinds) are shown
verbatim. An unknown value must never break a view.

### 2.8 Theme selection

Settings offers three choices: Light (paper), Night and System.

- With nothing chosen, the app is paper, whatever the browser prefers.
- System follows `prefers-color-scheme`: dark gives night, anything else gives paper.
- The choice is a per-browser convenience in `localStorage`, read inside
  `try/catch`. If storage fails, behave as if nothing was chosen.
- `<html data-theme>` carries the result. `ui/public/theme-init.js`, a small
  same-origin script in `<head>`, sets it before first paint, since the content
  security policy forbids inline script ([section 5](#5-serving-the-assets)). A unit
  test runs that file and holds it to the rule of `ui/src/design/theme.ts`.
- A choice made in another tab, and a change of the browser's preference while
  System is chosen, apply at once.

## 3. Stack and code layout

### 3.1 Dependencies to add

| Package | Why | Licence |
| --- | --- | --- |
| `@tanstack/react-table` | Tables | MIT |
| `@tanstack/react-virtual` | Row virtualization | MIT |
| `openapi-typescript` (dev) | Types from the contract | MIT |
| `@fontsource/inter`, `@fontsource/jetbrains-mono` | The fonts of section 2.4, self-hosted | OFL-1.1, [ADR 0032](adr/0032-inter-and-jetbrains-mono-under-the-ofl.md) |

Each goes in its own `build:` commit and must pass
`python/tools/check_licenses.py`. The only licence exception the UI adds is
[ADR 0032](adr/0032-inter-and-jetbrains-mono-under-the-ofl.md), for its two fonts
under the SIL Open Font License (`@fontsource/inter` and `@fontsource/jetbrains-mono`).

`openapi-typescript` reaches `js-yaml`, which depends on `argparse` (Python-2.0, not
on the [allowlist](adr/0009-dependency-license-policy-and-private-first-repo.md)).
`js-yaml` requires it only in `bin/js-yaml.js`, its own command line tool, which
nothing here runs. So `ui/pnpm-workspace.yaml` overrides that one edge to nothing and
`argparse` is not installed. This is not an exception: the package is absent, and
ADR 0009 allows choosing a form of a dependency that avoids an unlisted licence. The
override must go if a `js-yaml` upgrade starts to need `argparse` as a library, which
would show up as `pnpm api:check` failing.

Deliberately not added:

- **A fetch client library.** A small typed wrapper over the generated `paths` type
  covers what orrery needs (section 4).
- **A chart library.** Stats charts are a few inline SVG marks on shared axes.
- **A code editor.** Prompts, JSON and evaluator source use a mono `<textarea>`.
- **A JSON viewer or big-number library.** See
  [section 4.7](#47-payloads-numbers-and-text).

### 3.2 Generated types

`openapi-typescript` writes `ui/src/api/schema.gen.ts` from `api/openapi.yaml`. The
file is committed. `pnpm --dir ui api:types` regenerates it, and `just lint` runs
`pnpm --dir ui api:check`, which fails if it is stale, as
[architecture section 11.1](architecture.md#111-orrery-api) requires.

### 3.3 Layout

```
ui/src/
  api/         schema.gen.ts, client, errors, auth, json-text (the JSON tokenizer), json-lossless (its lines for the viewer)
  design/      tokens.css, primitives (DataTable, StateView, TimeRange)
  features/    one folder per screen in section 7, with its typed search params
  router.tsx   the route tree
  test/        the typed fake fetch, fixtures, rendering the whole app
  workers/     trace tree and payload workers, with a main-thread fallback
```

Filters, time range and selection live in typed URL search params, so every view
is a shareable link. Server state lives in TanStack Query. Query keys start with
the workspace id, and never contain a secret.

## 4. Talking to the API

The app is same-origin with `/api/v1`, so it needs no CORS. Every call goes through
one client module, which owns authentication, the workspace header, error decoding
and retries.

### 4.1 Authentication in local mode

With `ORRERY_AUTH=local` on loopback, requests without a key act in the default
workspace, so the app shows no sign-in. Browsers reach it at
`http://127.0.0.1:8484` or `http://localhost:8484`; both pass
[local HTTP admission](adr/0021-local-http-admission.md) of Host and Origin. Any
other origin gets 403, even with a key, unless it is `ORRERY_PUBLIC_URL` or listed
in `ORRERY_HTTP_ALLOWED_ORIGINS`.

### 4.2 Authentication with an API key

With `ORRERY_AUTH=api-key` there is no login or session endpoint
([gap L1](#92-limits-inside-served-screens)). So:

1. At startup the app calls `listWorkspaces`, with a stored key if it has one and
   without one otherwise. A 200 means proceed. A 401 with a stored key clears the key
   and tries once without it, because local mode still checks keys it is given. A 401
   without a key opens the sign-in screen.
2. Sign-in takes a pasted `orr_...` key and checks it with `listWorkspaces`.
3. Each request sends the key as `x-api-key`.
4. The key is kept in `sessionStorage`, so it survives a reload and dies with the
   tab. It never goes to `localStorage`, a URL, a query key, a log or an error
   report.
5. A 401 later on clears it and returns to sign-in with the path remembered. Sign out
   clears it and returns to sign-in without one, because the next key may belong to
   another workspace.

Job keys and worker tokens are not for the UI. Because a key held by the page is
readable by any script on the origin, the content security policy
([section 5](#5-serving-the-assets)) and the text-only rendering of payloads
([section 4.7](#47-payloads-numbers-and-text)) are part of this design. Everything
about the key lives in one module, so the HttpOnly cookie that architecture
[section 7](architecture.md#7-tenancy-and-auth) proposes could replace it without
touching screens.

### 4.3 Workspace scope

The workspace id is in the route. The client sends it as `X-Workspace-Id` on every
operation that takes it, which is all except the `/workspaces` operations. A key
that belongs to another workspace gets 403, and the app then says so. In local mode
it may select any workspace of the default organization.

### 4.4 Requests

- JSON bodies are `application/json`. Every `PATCH` declared as
  `application/merge-patch+json` must send that type; an explicit `null` clears a
  nullable field.
- A JSON body is at most 1 MiB (413). Bulk writes must batch to fit.
- Path parameters that are free text (`thread_id`, attachment `name`,
  `feedback_key`, `tag`) must be percent-encoded.
- Attachment downloads go through `fetch`, then a `Blob`, then a temporary object
  URL. A plain link cannot carry `x-api-key` or `X-Workspace-Id`. Attachments are
  offered as downloads only and are not shown inline.

### 4.5 Time ranges, cursors and sorting

Run, trace, thread and stats reads need a time range, and `from` must be before
`to`. The range control offers 1 h, 24 h (default), 7 d, 30 d and custom. A preset's
`to` is fixed when the query runs, so pages of one query stay consistent. Choosing
custom opens From and To filled with the window the list is showing, as of that
moment and to the minute, in the browser's time zone; they do not move while open.

Cursors are opaque and belong to one query and sort. Changing a filter, sort or
range starts again from the first page. Server order is kept. Timestamps have
microsecond precision, so the client must not re-sort by a parsed `Date`.

### 4.6 Errors, retries and polling

Every error view shows the response's `x-request-id`. `error.message` is safe to
show: the contract says messages never contain secrets or submitted values.

| Status | Response |
| --- | --- |
| 400 | Mark the field in `details.field`, else show the message |
| 401 | Clear the key, go to sign-in |
| 403 | Say which: authority or origin refused, or a key of another workspace |
| 404 | "Not found in this workspace", with a way back |
| 409 | Show the message where the action was, refresh the resource |
| 413 | Say the request was too large |
| 422 | Provider credential unusable: show the message, no retry |
| 429, or 503 with `Retry-After` | Wait that long and retry, up to 3 times, then show a retry button |
| 503 without `Retry-After` | Operator needed (a missing master key): say so, no retry |
| 501 | This process does not serve the API (its role is `ingest` or `worker`) |
| 500, or no response | Say so, offer retry |

Reads retry as above. Mutations never retry on their own: the form keeps its input
and offers Try again.

Polling is the live mechanism in v1. It stops when the tab is hidden, and it waits
out any `Retry-After`.

| What | Every | While |
| --- | --- | --- |
| Traces, first page | 5 s | Only the first page is loaded, the range ends at now and the project read has not answered 404 |
| Trace tree | 3 s, or 15 s above 5,000 runs | A real run of the trace has no `end_time`, or its root is awaited |
| Selected step | 3 s | That step is `pending` |
| Traces of a replay | 3 s | Its page is open, and the project they go to exists |
| Thread detail, last loaded page only | 5 s | The latest turn is `pending`, or is rootless with its root awaited |
| Experiment | 5 s | `status` is `running` |
| Rule statistics | 5 s | A backfill runs or jobs are queued |
| A job the user started | 2 s | It is `queued` or `leased` |

Stats do not poll, because they are a heavy read. They have a Refresh button.

### 4.7 Payloads, numbers and text

- **Inline or offloaded.** `getRun` returns values up to 64 KiB in `value`.
  Offloaded fields have `offloaded: true`, `size_bytes` and an 8 KiB `preview`, which
  is not valid JSON in general and must be shown as plain text. The full value loads
  only when the user asks, with `getRunPayload`, and the button states the size.
  A loaded value stays as it was read: when the step's size for that field changes,
  a note says so and offers the current value, and nothing fetches by itself.
- **Lossless numbers.** Payload numbers are preserved exactly
  ([ADR 0024](adr/0024-lossless-json-number-tokens.md)), and `JSON.parse` would round
  them. So run detail and payload responses are read as text and handled by a small
  tokenizer that keeps each number's source text. JSON the user edits is sent as
  typed after that tokenizer validates it, never re-serialized through `JSON.parse`.
  It takes what the server stores: 1,000 levels of nesting (`MAX_DEPTH` in
  `crates/orrery-core/src/json.rs`), a little more for a response's own wrapping, and
  strings of any length, which it scans without a regular expression.
- **Off the main thread.** Tokenizing and pretty-printing a run's payloads, on the trace
  screen, run in a Web Worker, with the one tokenizer in `api/json-text.ts`. The other
  screens that read a response as exact text tokenize it on the main thread: a dataset and
  its examples, the run under review, an evaluator and its revisions, a rule, an experiment
  and a comparison's feedback, a job's payload and result, as do the datasets and evaluator
  forms for what they hold. What that costs on the main thread has not been measured. The
  viewer virtualizes its lines and expands lazily.
- **Text only.** Payload strings are rendered as text. Markdown or HTML in a
  payload is never interpreted: a trace holds whatever an agent or a user wrote.

### 4.8 Secrets in the browser

A new API key's `key` and a provider `api_key` stay in component state only. They
are cleared when the dialog closes, and they are kept out of the query cache,
search params and logs. Secret inputs use `autocomplete="off"`. The API never
returns stored secrets, so the app has nothing to mask.

A provider `api_key` is typed into an uncontrolled `type="password"` input with no
`name`: React copies a controlled value into the element's `value` attribute, so a
controlled input would put the secret in the DOM's markup. It is read only inside the
mutation that sends it, because what a mutation is called with stays in its cache.

## 5. Serving the assets

`crates/orrery-api/src/assets.rs` is the router's fallback in the processes that serve
the API. Elsewhere the fallback answers 404.

**Build.** `pnpm --dir ui build` writes `ui/dist`, which is gitignored.

**Embedding.** The assets are embedded with `rust-embed` (MIT), declared with
`#[allow_missing = true]`. Debug builds read `ui/dist` from disk and release builds
embed it, so `just run` shows the UI once `pnpm --dir ui build` has run. `allow_missing`
matters because `scripts/check.sh` runs `cargo build` before the UI build, so a clean
checkout has no `ui/dist` at compile time. A build script rebuilds a release binary
when `ui/dist` changes, and warns when it is absent. It warns rather than fails,
because the test images (`deploy/test/orrery.Dockerfile`) and `scripts/security.sh`
build a release binary with no Node and need no UI. `just release` is the build that
ships: it builds the UI first and stops if `ui/dist/index.html` is absent.

**Roles.** `all` and `api` serve the assets. `ingest` and `worker` keep today's 404.
A split deployment needs no change, since its load balancer sends everything except
the ingest paths to `api`.

**Routing, for a request reaching the fallback:**

1. A `GET` or `HEAD` naming an embedded file gets that file with its content type.
2. A `GET` or `HEAD` that accepts `text/html`, outside `/api`, `/langsmith`, `/v1`,
   `/assets`, `/healthz`, `/readyz` and `/metrics`, gets `index.html`.
3. Anything else stays 404, in its surface's error shape. An unknown `/api/v1` path
   must keep its `Error` body.

**Caching.** `/assets/*` files have hashed names:
`Cache-Control: public, max-age=31536000, immutable`. `index.html` and everything
else: `no-cache`.

**Headers.** Asset responses pass through the same layers as every response: request
ids, `observe`, and the headers of
[architecture section 11.1](architecture.md#111-orrery-api) (`nosniff`, CORP, COOP,
`Cross-Origin-Embedder-Policy: require-corp`). Local admission covers them too.
`index.html` adds a content security policy:

```
default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self';
font-src 'self'; connect-src 'self'; worker-src 'self'; base-uri 'none';
form-action 'none'; frame-ancestors 'none'
```

No script, style, image or font comes from another origin. The build inlines no asset
as a `data:` URL (`assetsInlineLimit: 0`), since the policy would refuse it. The bars' positions must
be set through React's `style` prop, which uses the CSS object model and is allowed,
and never through an inline `style` attribute in served HTML.

**Development.** `just ui-dev` runs Vite, with a proxy of `/api` and `/langsmith` to
`127.0.0.1:8484` (`ui/src/dev-proxy.ts`), where `just run` serves orrery. `changeOrigin`
sets the Host orrery admits. The browser sends an Origin with every `POST`, reads such
as the Traces query included, and orrery refuses the dev server's origin. So the proxy
forwards the Origin of the dev server's own pages, on a loopback host, as orrery's own,
and passes any other Origin unchanged: a page of another site that posts to the dev
server is refused as before. No `ORRERY_HTTP_ALLOWED_ORIGINS` is needed.

**Tests.** `crates/orrery-api/tests/ui_assets.rs` drives the real router, with stores
that never connect, so it needs no container. It shows that `/` and a deep link return
`index.html` in a process that serves the API, that an unknown `/api/v1` path keeps its
`Error` body, that a process that does not serve the API still answers 404 at `/`, and
that the headers above are present. The rules themselves are unit tests in `assets.rs`.

**In a browser.** `just ui-e2e` (`scripts/ui-e2e.sh`) runs
every `js/e2e/tests/ui_browser*.test.mjs` against the release binary, which embeds the UI,
on a compose project of its own (`orrery-uiw`), in local mode and with API keys. It
sends runs through the real `langsmith` SDK and drives headless Chromium through
`playwright-core`: opening a project with no sign-in, the project and workspace
switch, real rows with their status words and values, search, a status filter and
Errors only, a server-side sort both ways, the second page on scroll and Refresh, the
runs view, a filter the server refuses, the theme choice across a reload with the fonts
loaded from this origin, phone width with Menu and no sideways scroll, the Projects
screen by keyboard alone at 360 px in both themes (create, a taken name, rename and
delete, with the focus ring read from the page), Feedback by keyboard alone at 360 px in both themes against the real API (a categorical score, a free-text value, a refused field and the button it moves, an edit and a delete, an error entry's word, a row opened from another value, a Target link's own ring, the open row's `aria-current`, and a comment-only edit of a score outside its key's bounds), Threads by keyboard alone at 360 px in both themes on real threads (a free-text id with a slash and a space through the route and the API, turns in start order, a failed turn, an open turn that reads running, feedback added by keyboard), sign-in with a
good and a bad key, a key refused later, workspace settings: general, keys,
credentials, feedback keys, model prices, and a queued job listed, cancelled and retried
on its page with no worker taking it (the local process supervises a worker for
evaluators and experiments only, so a credential check stays queued for the test), and
the datasets screens: a dataset made through the UI, examples added and edited with
their digits kept, versions and tags, an older version read-only, and phone width by
keyboard in both themes, and the evaluator screens: a code evaluator made through the
form with refused definitions and a taken name marked where they were typed, saved as
a revision with the earlier one read-only, tested on a real run by the worker that
process supervises, and deleted; and phone width by keyboard in both themes. It also reads the headers, the caching
and the font and licence files from the binary. Every page fails on a request to
another origin, a content security policy report or a script error.
`ui_browser_admin.test.mjs` adds, with data made through the API and the SDK, every
screen built so far at desktop and phone width and in both themes, the empty states,
and each screen's main path: the sign-in by keyboard and Sign out, General, a key that
works and then stops, a credential tested directly and through a worker, every feedback
type with a rubric holding a key, a job in each state, with a worker token standing in for
a worker, and the next page of a long list of prices or jobs, which waits for the reader. Screenshots of both themes land in `ORRERY_UI_E2E_SHOTS`. It is not in CI yet, since it needs a
Chromium.

`ui_browser_quality.test.mjs` adds, in a workspace of its own with data made through the
real API and SDK: every screen of Traces, datasets, evaluators, rules, experiments, the
comparison and review queues in both themes and at both widths, each with no sideways
scroll, a focus ring on each tab stop, 44 px targets at phone width and only the colours
of section 2.2; a workspace's empty states and an unknown id's not-found page; runs from
Traces carried through a dataset and an experiment over it to a comparison with an SDK
experiment; a rule evaluating a trace sent after it; a review whose feedback the SDK
reads and whose run is copied to a dataset; a judge tested against a provider local to
the test; what a URL names across a reload and back; and reads and a write with an API
key.

`ui_browser_replay.test.mjs` changes a step of a small Python agent's trace and gives the
command the page writes to a shell, as a reader would. It stops at the e-mail nobody
allowed, sends one once the page's box is ticked, and shows the new trace beside the
original. What the tools did is counted in a file of the test's, and the model is a server
of the test.

## 6. Shared states

Every screen uses one `StateView` for these. Screens in section 7 state only what
is specific to them, and "standard" means this table with no addition.

| State | Rule |
| --- | --- |
| Empty | Say what is missing and the next step. Separate "nothing exists yet" from "nothing matches", which offers Clear filters. |
| Loading | First load: the orbit motif and "Loading ...". The page frame stays. Refetches and a changed filter keep the previous data on screen, with no flicker, but another project's or workspace's data never stays, and an empty state waits for the answer. A read still waiting after 5 s adds "Still working". |
| Error | [Section 4.6](#46-errors-retries-and-polling), in place of the content it concerns. Data already on screen stays, with a line saying it may be stale. |
| Running spans | [Polling](#46-errors-retries-and-polling). An open run reads running and has no latency. orrery has no zombie detection in v1, so a long silence is shown as a fact ("last event 2 h ago") and never as "dead" or "stuck". |
| Large data | Virtualize rows at 44 px. Load 50 rows a page, on scroll. Never fetch a whole collection. Show a preview and fetch the full value on demand. |

## 7. Screens, in build order

**Before any screen**, in this order: the `build:` commits of section 3, then tokens
and themes, the API client, asset serving, and the shared `StateView`, table and
time range primitives.

The order below puts each screen after what it needs. Tracing comes first because
it is the product's core. Settings comes before datasets because evaluators and the
experiment runner need a provider credential.

### 7.1 Shell and sign-in

**Purpose.** The frame, the way in, and choosing a workspace and project.

**Routes.** `/` redirects to the last used project, else to the first workspace's
project named `default`. `/sign-in`. Everything else sits under
`/w/$workspaceId`.

**Operations.** `listWorkspaces`, `listProjects`.

**States.**

- Empty: not expected, since every workspace has a `default` project. If a list
  comes back empty anyway, say so and link to Projects.
- Loading: standard.
- Error: 401 opens sign-in. 403 from admission explains that the app was opened at
  an origin orrery does not admit. A stored workspace or project that no longer
  exists falls back to the default instead of failing.
- Running spans: none.
- Large data: the project switcher searches with `name_contains` and pages by
  cursor.


### 7.2 Projects

**Purpose.** See and manage a workspace's tracing projects.

**Route.** `/w/$workspaceId/projects`

**Operations.** `listProjects` (`kind=tracing`, `name_contains`), `createProject`,
`getProject`, `updateProject`, `deleteProject`.

Columns: name, description, last run (`last_run_start_time`), created. Per-project
volume is not offered ([L8](#92-limits-inside-served-screens)). The `evaluators`
project is an ordinary tracing project and is listed like any other. Delete
confirms in words what the contract says: the project leaves every list at once,
and its runs stay readable by run and trace id. `heartbeat_ttl_seconds` is reserved
and is not shown. A sent write cannot be called back, so while one is on its way its
panel stays: Cancel, New project and the rows' Edit and Delete wait for the answer.

**States.**

- Empty: a search with no match; a workspace always has `default`.
- Loading: standard.
- Error: standard. 409 on a taken name marks the name field.
- Running spans: none.
- Large data: standard.


### 7.3 Traces

**Purpose.** The main working screen: find traces, spot failures, open one. Also the
runs table (every run rather than one row per trace), as a view of the same screen.

**Route.** `/w/$workspaceId/p/$projectId/traces`, with search params for range, `q`,
errors only, filters, sort and `view=traces|runs`.

**Operations.**

- `queryTraces` for the default traces view, one row per trace in `start_time` order
  ([section 8](#8-traces-without-a-root)).
- `queryRuns` with `root_only: true` when another column sorts the traces view, and
  `root_only: false` for the runs view.
- `getProject` for the title and the empty state.
- `listFeedback` with the head runs on the page, 50 at a time, and `key=correctness`, for
  the Answer column.
- `createExamplesFromRuns` with `listDatasets`, and `addAnnotationQueueItems` with
  `listAnnotationQueues`, for the bulk actions.

The header row has a search box bound to `search`. Under it, the loaded count, an
Errors only toggle and a Not wanted toggle (accent while pressed), an Every run toggle for
the runs view, the Filters button and the range. Columns: Trace, Status, Answer, Started,
Latency, Tokens, Cost, all but Status and Answer sorted by the server. Answer is what a
reader said of it on the trace's page, "wanted" or "not wanted", else the newest score
anything else gave it under `correctness`, such as "scored 0.25", else `-`. It arrives
after the rows, and when it cannot be read the rows stand without it. Not wanted keeps
what has a `correctness` score below 0.5, whoever gave it. A null `name` reads "unnamed"
in `muted`. On `queryTraces` a filter and the search match a trace when any of its runs
matches, so Errors only finds a failed child under a successful root; the Filters panel
says so.
Sorted by anything but time, the list is `queryRuns` over root runs, which a filter
reads alone, and the page says traces without a root are not in that sort. The
count says "50 loaded", adds ", more to load" while `next_cursor` is set, and never
claims a total ([L2](#92-limits-inside-served-screens)).

A Filters panel builds a `RunFilter`: run type, status, latency, tokens, cost, tags,
metadata key and value, feedback key and score. Tag and metadata fields are free text
([L3](#92-limits-inside-served-screens)). A filter may have at most 32 levels, 512
nodes and 4,096-byte strings. The filter lives in the URL.

Rows link to `/w/$workspaceId/traces/$traceId`; in the runs view, with `?step=` set to
that run. A Select toggle reveals a checkbox column, so the table stays calm by
default. A trace without a root has its box disabled, and the page says why. Add to
dataset takes at most 1,000 runs. Add to review queue takes the selection, or "all
matching" through `run_filter` and `max_items`.

**States.**

- Empty, three kinds:
  - The project has never had a run (`last_run_start_time` is null): show how to send
    traces: `LANGSMITH_TRACING=true`, `LANGSMITH_ENDPOINT=<origin>/langsmith` and
    `LANGSMITH_PROJECT=<name>`, or `OTEL_EXPORTER_OTLP_ENDPOINT=<origin>` and
    `OTEL_EXPORTER_OTLP_HEADERS=Langsmith-Project=<name>`, without which OTLP spans go
    to `default`. Outside local mode a key is needed as well.
  - The project has runs, but none in this range: name the latest run's time and
    offer a wider range.
  - A filter or search matched nothing: offer Clear filters.
- Loading: standard.
- Error: a refused filter opens the Filters panel with the server's message above the
  fields. It marks the panel and not one control, because the API names the field
  `filter` as a whole. The Filters button can close the panel, and the message then
  stands where the rows would be.
  429 and 503 per section 4.6.
  A failed next page leaves the rows, a Try again button and Refresh. Nothing asks for
  that page again until one is pressed, and polling waits for them too, because a poll
  would hide the failure.
  A project that does not exist reads as an empty page from `queryRuns`, and an id that
  is not a UUID as a 400 on `project_ids`, so both wait for `getProject`, filtered or
  not. A 404 there shows "Not found in this workspace" alone, with no loaded count and
  no Clear filters.
- Running spans: a `pending` row reads running with latency `-`. Tokens and cost show
  whatever has rolled up so far. Polling refreshes the first page only. Once the user
  loads a second page, polling stops and a Refresh button takes over, so rows do not
  move under them. Refresh returns to the top with one fresh page, and polling resumes.
  Select holds the rows the same way while it is on, so a press cannot land on the
  row a poll or a returning connection just moved there: Refresh takes over, and
  polling resumes once Select goes off.
  Coming back to a list with several pages, or reconnecting, reads nothing again.
  A next page loads when the user has scrolled near the end, however tall the window.
  Only a first page too short to fill the view loads the next one by itself, because
  nothing could scroll to it.
- Large data: virtualized rows. Previews are not columns: they are up to 2,048
  characters each. A trace can change position, project and start time when its root
  arrives, so a refreshed page is deduplicated by `trace_id`.
- Rootless traces: [section 8](#8-traces-without-a-root).

**What the plan left open.** Only a ticked row still in the list counts, so what is sent
is something the reader can see and untick; turning Select off forgets the ticks. A form
keeps the runs it opened with, so a list read again behind it cannot change what it
sends or leave it with nothing to send. The
ticks live in the page and not the URL, because a link cannot carry 1,000 ids. Add to
dataset copies an open run as it stands and says so first. Add to review queue starts on
the selection when there is one. All matching sends the list's own query over the window
its rows were read from, in its order, and its limit is 1 to 1,000. There is no total
([L2](#92-limits-inside-served-screens)), so a result that reaches the limit says more
may match. A result names how many runs landed and links to where they went. In the
traces view "all matching" is the run query of the list, `root_only` included: the root
runs that themselves match. A rootless trace's head is a child, and a trace listed only
for a failed child has a root that may not match, so neither is added, and the dialog
says so. The runs view reaches every run its list shows.


### 7.4 Trace detail

**Purpose.** Follow one request: how it moved through the agent, what came out at which
moment, where it broke, and whether the answer is the one the reader wanted. This is the
screen the design is centred on.

**Routes.** `/w/$workspaceId/traces/$traceId?step=<run id>`, and for a replay
`/w/$workspaceId/traces/$traceId/replays/$replayId?run=<trace id>`. Neither is nested under
a project: a trace can span projects, and a deleted project's traces stay readable by
id.

**Operations.**

- Tree and waterfall: `getTrace`, plus `getProject` for the breadcrumb. A 404 there
  only drops the project name.
- What each step says in the flow: `queryRuns` filtered to the trace, whose previews are
  enough for one line; at most the first 1,000 steps.
- Step detail: `getRun` with the `trace_id` hint, `getRunPayload`, `getRunAttachment`.
- Feedback: `listFeedback` with `trace_id` once for the trace, `listFeedbackConfigs`,
  `createFeedback`, `updateFeedback`, `deleteFeedback`.
- Actions: `createExamplesFromRuns`, `addAnnotationQueueItems`, on the selected step
  once it has ended: while it runs there is no merged output to copy. A step whose verdict
  names a wanted answer becomes an example with that answer as its reference, through
  `getExample` and `updateExample`.
- Replays: `createReplay`, `listReplays`, `getReplay`, and `queryRuns` over the replay's
  project, filtered by its id in the metadata, for the traces the agent wrote.

**Header.** "All traces", `/`, the name of the head (`head_run_id`), and an attention word such as
"1 step failed" in accent, counted from `runs`. When `run_count` exceeds the real runs returned
it reads "at least 1 step failed". Trace token and cost totals sit beside it.

**Flow.** The trace drawn as the architecture the request went through, from a Request card
to an Answer card. The graph is inferred, because no SDK sends one: steps of one parent
with the same name and type are one place, with a count such as "llm ×2"; places that ran
one after another are joined by a line in the order their calls began, and places that
overlapped are side by side. A line that goes back shows a loop. A step with steps inside
opens and closes. Each card says what it is, how long it took or how it stands, and one
line of what came out of it; the card of the innermost failed step says "broke here". A
card is a link to its step, and a card of several calls to the last one, or to the failed
one. Between two crowds of parallel places the lines are thinned out. A trace of more than
5,000 steps, or with more than 200 different places on one level, has no flow, and the page
says so.

**Playback.** Replay goes through the trace one start or end at a time, in the order they
happened and at an even pace, whatever the real gaps were. The flow, a line across the
waterfall and a sentence such as "1.12 s web-arama returned" show the same moment. Back,
Next, the slider and Go to the failure stop it at a moment, which opens that step in the
panel and the URL; while it plays no step is read. Show all returns to the whole trace.

**Tree and waterfall** share one row per step: name, bar, time.

- `runs` arrive in `dotted_order` with `depth`, so rows flatten in one pass. Collapse
  state is client-side. `rendered_parent_run_id` is the displayed parent.
- The time axis runs from the trace's `start_time` to its `end_time` or, while it is
  open, the last poll. Five ticks.
- Default selection: where a failure began, which is the innermost failed step under the
  first failed one, else the first real run, decided once when the tree first answers. A poll that finds an earlier failure does
  not move it.
- An error step has an accent name and bar.

**Step detail** is the panel of section 2.5. Duration from `latency_ms`. Tokens are
the rolled-up `total_tokens`, and the run's own usage (`usage_details`) is in More.
Model from `model`. Then the error block, Input, Output, the verdict, and Feedback with an
add form. A failed step that only passes on what broke inside it links to where it broke,
and a place called several times has Previous and Next.

Input and Output read as a person would say them: the messages of a conversation with
their tool calls, or the one text the payload holds, in the shapes OpenAI (chat
completions and responses), Anthropic and LangChain send, and those OpenTelemetry spans are
stored in. JSON, beside the heading, shows the payload itself, and
it is what shows when none of these shapes fits.

The verdict asks "Is this the answer you wanted?", or "output" on a step inside. Yes and No
are written at once, as one feedback entry with the key `correctness`, a score of 1 or 0
and the source `app`; No then asks what was wanted instead, kept as `correction`, and why,
kept as `comment`. Changing one's mind updates that entry, and Clear deletes it. The verdict
shows on the step's card and in the list of traces. An evaluator's entry under the same key
is its own opinion, and stays in Feedback.

Edit and run again, on an ended `llm` step whose input reads as a conversation or one text,
opens a form in the panel: a provider credential, the model, and every message to change. A
system message can be added where there is none. It sends them with the step's own settings
and tools through `chatWithProviderCredential`
([ADR 0044](adr/0044-a-person-can-run-one-model-call-again.md)), and names what a chat
completion has no place for, such as an image. The new answer stands under the first one,
Before and Now, each with its model, time and tokens. Keep as the answer I wanted writes it
into the verdict as the `correction`, and Copy the messages takes what was sent back to the
agent's code. Only that step runs: the steps after it, and the trace, stay as they were. An
input stored apart is read when the form opens. With no credential in the workspace, only
the way to Settings shows.

Run the agent from here, on an ended step inside an agent that the LangSmith SDK traced,
changes what the step was given or what came out of it
([ADR 0045](adr/0045-replay-an-agent-from-an-edited-step.md)). Each text of a conversation is
a field, tool calls included; anything else is edited as JSON, and every value keeps the
digits it had. An answer the helper cannot give back, such as a streamed one, says so instead.
orrery runs nothing: Get the command saves the change and opens the replay's page. A step lists
the replays made from it, and the root those of the whole trace.

**A replay** has a page of its own. Until the agent has run, it shows the command, where the
agent starts, and a tick for each step that needs a yes to run again. None is ticked at first,
and the ticks go into the command and nowhere else. A name with characters a terminal would act
on is never put there, because anything with an API key can name a step. When a trace arrives,
the page shows the original on the left and the replay on the right, one under the other when
narrow: how each ended, the verdict on the new answer, and the steps from the changed one on,
each with what the replay did with it. A replay that stopped says at which step and why. The
newest run of the agent shows, and `run` in the URL picks another. Once the project the traces go
to is deleted there is no command, and the page says to change the step again.

A More disclosure holds tags, metadata (from `extra.metadata`, since the
flattened `metadata` is cut at 1,024 bytes), events, attributes, `serialized`, span
links, attachments, first token time, and ids including `otel_trace_id` and
`otel_span_id`. A span link opens its own trace at that run.

**States.**

- Empty: a selected `step` outside the loaded runs still opens through `getRun`, with
  a note that it is not in the tree.
- Loading: the tree and the panel load independently.
- Error: a 404 on the trace says it is not in this workspace, and offers retry since a
  just-sent trace may not be readable yet. A failed `getRun` leaves the tree working.
- Running spans: an open run's bar extends to the last poll, Time reads running, and
  Output reads "No output yet". `last_received_at` from `getRun` gives "last event
  ...".
- A trace without a root: under the header, in `muted`, its `root_state` as in
  [section 8](#8-traces-without-a-root), and "its parent is in another process" when
  `remote_parent` is true. Its head names it, and is not its outcome.
- Placeholders (`placeholder: true`): a parent that has not arrived. The name reads
  "not received", with no bar, status or `getRun` call. Its `pending` status is not
  an observation and must never read as running.
- Broken instrumentation: `cycle` and `identity_conflict` show a short note on the
  row, because the stored data is what is wrong. The note says the displayed edge was
  repaired ([ADR 0025](adr/0025-run-identity-and-trace-forest.md)).
- Large data:
  - The API returns at most 50,000 runs, the earliest. Above that, say "first 50,000
    of N" ([L5](#92-limits-inside-served-screens)).
  - Rows are virtualized. Above 2,000 runs (taken as a response over about 1 MB) a Web
    Worker prepares the row list. Without a worker, or if one cannot start, the main
    thread does it.
  - Payloads follow [section 4.7](#47-payloads-numbers-and-text). A 429 from the read
    budget means retry after the delay.


### 7.5 Threads

**Purpose.** Read a conversation as its turns.

**Routes.** `/w/$workspaceId/p/$projectId/threads` and
`/w/$workspaceId/p/$projectId/threads/$threadId`. Thread ids are free text of up to
1 KiB and must be encoded.

**Operations.** `queryThreads`, `getThread`, `listFeedback` (`project_id` and
`thread_id`), `createFeedback`, `addAnnotationQueueItems`.

List columns: first input preview, turns, errors, last active, tokens, cost. The
detail page shows the thread's summary and its turns in start order, each with input
and output previews and a link to its trace. Thread feedback sits at the end.

The list reads a window of the last 24 h by default, like Traces, and is not polled
([section 4.6](#46-errors-retries-and-polling) has no entry for it), so a Refresh
button is always there. A preview is JSON text and reads as sent. Last active is
`last_start_time`, the field the list is ordered by. Errors is `error_count`, root
turns that failed; rootless turns and those holding a failed run are named apart on the
list and the page, never added in.

The thread's page also reads `listFeedbackConfigs`, so its add form is the step's form,
and `listAnnotationQueues`, to pick a review queue. It shows `feedback_stats` above the
entries, because they cover the thread and its turns, while the entries are the
thread's own (`listFeedback` with `thread_id`). Entries are read and added here; editing
them is not one of this screen's operations. An add re-reads the thread as well as the
entries, so `feedback_stats` counts the new one. A poll or a re-read asks the server for
the last loaded page alone, since each read recomputes the whole thread's summary and
that page's summary is the one shown; a turn on an earlier page keeps what it had when
its page was read. Each turn is a block as tall as its previews,
which read as sent and whole, so turns are not virtualized. They load 50 at a time when
the user presses Load more turns, which keeps Thread feedback within reach at the end
however long the thread is; when the last page has come, the keyboard moves to its first
turn, and a failed next page says so beside the button. A preview that reaches 2,048 scalar values says that it was cut.

**States.**

- Empty: explain that a thread needs a `thread_id`, `session_id` or `conversation_id`
  metadata key, or an OTLP `session.id` or `gen_ai.conversation.id`.
- Loading: standard.
- Error: standard.
- Running spans: a `pending` turn reads running. `last_end_time` never means the
  thread is complete, so no "finished" word is derived from it.
- A rootless turn: its outcome, previews, tokens and cost come from
  `ThreadDetail.rootless_traces`, as in [section 8](#8-traces-without-a-root); its head
  run's own are a child's, so they are not shown.
- Large data: the list and the turns page by cursor. Previews are cut at 2,048
  characters, so a turn links to its trace for the rest. The summary covers all turns,
  whatever page is loaded.


### 7.6 Stats

**Purpose.** How a project behaves over time.

**Route.** `/w/$workspaceId/p/$projectId/stats?range&interval&root_only`

**Operations.** `getProjectStats`.

A totals line in mono: runs, errors, error rate, rootless traces and those with
errors (beside the run counts, never added in), p50 and p99 latency, tokens, cost.
Then charts sharing one time axis: runs and errors, error rate, latency p50 and p99,
first token p50, tokens, cost. Marks use `bar` and `ink`, and only errors use accent.
Then a feedback table per key from `feedback_stats` and `project_feedback_stats`.

The interval defaults to the one whose bucket count is closest to 120, by ratio; a tie
goes to the shorter one. The server refuses more than 2,000 buckets, so the selector
hides intervals that would exceed that for the chosen range, counting a range that
does not start on a bucket boundary as one bucket more than it spans. A custom range
that even 1 d cannot fit reads nothing and says it is too long to chart.

A reader runs across all charts: pointing at one, or focusing it and using the arrow
keys, shows the figures of that interval in words, since `bar` alone cannot carry a
value. Each chart states the top of its scale, and its baseline is 0.

**States.**

- Empty: `totals.run_count` and `rootless_trace_count` are 0: "No runs in this range".
  Buckets are dense, so an empty range still returns zeros.
- Loading: this read may take up to 36 s, so "Still working" matters here.
- Error: after a 503 with `Retry-After` has used up its retries, suggest a shorter
  range, since the read may have passed its deadline.
- Running spans: open runs have no latency, so they count in volume and not in the
  quantiles. No polling.
- Large data: a null quantile or cost in a bucket is a gap in the line, never 0. Above
  8,192 observations the quantiles are estimates; a note says so. Feedback tables show
  at most 100 keys and 20 value labels.


### 7.7 Feedback

**Purpose.** Review the scores and comments on a project, and correct them. The add
and edit form built here is the same one the step panel and the thread page use.

**Route.** `/w/$workspaceId/p/$projectId/feedback?key&source`

**Operations.** `listFeedback` (`project_id`, `key`, `source_type`), `getFeedback`,
`createFeedback`, `updateFeedback`, `deleteFeedback`, `listFeedbackConfigs`, and
`getProjectStats` to suggest keys.

Columns: key, score, value, comment, source, target, time. The form renders by the
key's config: a range for continuous, choices for categorical, free text for freeform.
A key without a config is free text.

Writes from the UI must send `source_type: "app"` (the default is `api`) and a
client-generated `id`, which makes a retry idempotent. A 400 on a value that does not
fit its config marks the field. A `model` entry with `source_run_id` links to the
evaluator's run.

**States.**

- Empty: no feedback yet, and how it arrives (the panel, evaluators, review queues,
  SDKs).
- Loading: standard.
- Error: standard. Feedback may name a run that is not stored yet, so a target link
  that 404s must not fail the row.
- Running spans: feedback on an open run is allowed and needs no special state.
- Large data: `value` and `correction` are any JSON and stay collapsed. `is_error`
  entries read in accent.

The form is `ui/src/features/feedback/feedback-form.tsx`. It settles what the rule above
leaves open:

- A continuous key is a number field with its bounds in the label, not a slider: a
  bound is optional, and an entry may have no score at all.
- A free-text key sends its text as `value`, a string. An entry that already holds a
  number keeps a Score field when it is edited, so a score without a config can still be
  corrected.
- A `value` or `correction` that is JSON other than a string is read here and not
  edited, in the panel where `getFeedback` keeps its numbers exact, bare numbers included.
  When a category's score changes and the entry's value named the old category, by label
  or by number, the value moves with it.
- The fields a key's config decides wait for `listFeedbackConfigs`. While it is unread
  or has failed the form offers neither Score nor Value and sends neither, so a key with
  a config cannot be written as free text; the failure says so in their place, with Try
  again. Key and Comment stay, and an edit keeps only the Comment.
- A stored score the bounds no longer allow is not re-checked by an edit that leaves it
  alone: the number field only carries its bounds once the score itself is changed.
- A 400 marks the field in accent, 2 px, and the field's `aria-describedby` names the
  message. A refusal moves the focused submit button into view at phone width.

An entry opens in a panel beside the list, below it at phone width, and the selection
stays out of the URL, whose params are `key` and `source`. So the row opens by a button,
not a link, stretched over the row as a row's link is: a click on any other value opens
it too, unless it ended a selection, and its focus ring is the row's. A Target link stays
above it with a ring of its own. The open row is marked with `aria-current` as well as its
surface. An `is_error` entry also says `error` in the row. A filter or a refresh that
drops the open row closes the panel for good: it does not come back when the row does. On this page Add feedback
writes a project entry, the one target it has; the step panel and the thread page add
theirs. The key filter and the form suggest the keys of the workspace's configs and those
seen in the project's stats over the last 30 days, a read made once per visit.


### 7.8 Workspace settings

**Purpose.** Everything that configures a workspace.

**Routes.** `/w/$workspaceId/settings/` followed by `general`, `api-keys`,
`credentials`, `feedback-keys`, `prices` or `jobs`, the last with `/$jobId` for one
job.

**General.** `getWorkspace`, `updateWorkspace`, `listWorkspaces`, `createWorkspace`.
Holds the theme choice, and Sign out when a key is in use. Create is local mode only
(403 with a key), so it is hidden when a key is in use.

**API keys.** `listApiKeys`, `createApiKey`, `revokeApiKey`.

- A new key is shown once, with Copy and a plain warning, and goes as section 4.8 says.
- Rows show name, prefix, created, last used, expiry. Revoked keys sit apart.
- Revoking the key in use is warned about first; the prefix identifies it. The next
  request is then a 401.

**Provider credentials.** `listProviderCredentials`, `createProviderCredential`,
`getProviderCredential`, `updateProviderCredential`, `deleteProviderCredential`,
`testProviderCredential`, `getJob`.

- The form takes name, `base_url`, default model, extra headers, rate limits and the
  write-only `api_key`. Editing leaves `api_key` empty, and filling it rotates.
- `provider` has one value, so there is no selector.
- Test makes a real provider call, which spends money, and the button says so. A 200
  with `ok: false` is a failed test, not an API error: show `error` and
  `provider_status`. With Through worker, a 202 returns a job to poll.
- An edit reads the credential again with `getProviderCredential`, and a save sends only
  the fields that changed as a merge patch. `extra_headers` is replaced whole, as the
  server does; a test uses the credential's default model unless another is typed.
- Enter in Test's Model field sends nothing; only the button that says it spends money
  does.
- A save refused on a field moves focus to that field and brings its message into view,
  since on a phone the form scrolls and the field can be far above Save.

**Feedback keys.** `listFeedbackConfigs`, `putFeedbackConfig`, `deleteFeedbackConfig`.
A 409 on delete means a rubric uses the key.

- A save replaces the whole config, and the form says that new feedback must fit it
  while feedback stored before keeps its values. The key cannot change after it is
  created. New refuses a key that already has a config, since a `PUT` would replace it;
  it stays unavailable until the list has loaded once, since the check needs it.
- Rows are value and optional label: the categories of a categorical key, or the
  labelled points of a continuous one. A row left blank is no row.
- The API has no read of one key, so an edit starts from the row of the list.

**Model prices.** `listModelPrices`, `createModelPrice`. Rows are never changed or
removed, and a new row applies only to events received from now on. The form says so.
A 409 means the workspace has its 500 rows. The list pages by cursor, newest first as the
server gives it, and a price with a global scope reads `global`, with its `source`. The form
takes the token-type breakdown as rows of name and price, a valid-from date (the start of
that day in UTC), and a priority, which sends the contract's default of 0 when left empty.
A row's cells are cut to one line and it opens nothing else, so each has a View button: a
read-only dialog with the whole pattern, provider, prices and token types.

**Jobs.** `listJobs` (`kind`, `status`, `rule_id`, `experiment_id`), `getJob`,
`retryJob`, `cancelJob`.

- The filters live in the URL, one status and one kind at a time, and the page of one job
  keeps them for the way back. A kind the URL names that the page does not know still shows
  as selected, since the list of kinds grows.
- The list polls its first page every 2 s while a job on it is `queued` or `leased`, and
  only while one page is loaded, so rows do not move under a reader further down. It says
  a worker must be running while a queued job is on the page (gap S1).
- Retry and Cancel sit on the page of one job, each behind a confirmation. Retry says that
  it can call a provider again, which costs money. A job an experiment owns is refused here
  with a 409, and the contract does not expose which jobs those are, so the confirmations
  say so. The button goes away with its action, so focus moves to All jobs, and the list
  goes back to its first page, so it reads itself again on the way back.
- `getJob` is read as text, so numbers in `payload` and `result` stay exact.

**States.**

- Empty: no credentials yet: explain that evaluators and the experiment runner need
  one. No keys yet: in local mode, none are needed to use the UI; SDKs on other hosts
  need one.
- Loading: standard.
- Error: a 503 without `Retry-After` on credentials means `ORRERY_MASTER_KEY` is
  missing: an operator must set it. A 422 means a stored credential cannot be
  decrypted. A 409 on credential delete means a live evaluator or running experiment
  uses it; the dialog links the running experiments `details.experiment_ids` names, and
  says when the ten it may hold could be cut short.
- Running spans: none. A job `queued` or `leased` polls, and shows `attempts`, and
  `last_error` in accent when failed.
- Large data: prices and jobs page by cursor. A job's `payload` and `result` use the
  collapsed JSON viewer. `getJob` is 404 after terminal detail is compacted (30 days by
  default), so say that rather than a bare not found.


### 7.9 Datasets

**Purpose.** Keep versioned examples to test against.

**Routes.** `/w/$workspaceId/datasets`, `/w/$workspaceId/datasets/$datasetId` with
`version`, `tag`, `as_of` and `split` search params, and
`/w/$workspaceId/datasets/$datasetId/examples/$exampleId`.

**Operations.** `listDatasets`, `createDataset`, `getDataset`, `updateDataset`,
`deleteDataset`, `listDatasetVersions`, `putDatasetTag`, `deleteDatasetTag`,
`listExamples`, `createExamples`, `getExample`, `updateExample`, `deleteExample`,
`getExampleAttachment`, and `listExperiments` (`dataset_id`) for its experiments.
`createExamplesFromRuns` is reached from traces.

The page says which version it reads, from `ExamplePage.version`. Only one of
`version`, `tag` and `as_of` applies at a time. An older version is read-only, with a
link to the latest. Every write creates a new version, and the form says so. The tag
`latest` is reserved. Stored schemas are shown but not enforced
([ADR 0012](adr/0012-dataset-schemas-are-stored-not-enforced-yet.md)). An example with
`source_run_id` links back to its run.

Pasted JSON or JSONL import is client-side: batches of at most 1,000 examples and
under 1 MiB, each making one version. The form says how many versions that will be.
While batches remain, the dialog cannot be dismissed and offers Stop after this batch,
because a batch on its way cannot be called back; it then says what landed and Add the
rest goes on from the next one. Leaving the page stops it the same way.

A version's row names its tags as text, because rows have one height. Each tag is a
link that reads it, with Remove beside it, in a list above the table, which also makes
`tag` reachable from the screen.

**States.**

- Empty: `latest_version` 0: add examples, or add runs from Traces. A time before the
  first version reads an empty page at version 0.
- Loading: standard.
- Error: an unknown version or tag is a 404: offer the latest. 409 on a taken name.
- Running spans: none. A write committing while a page reads may show in it, so the
  version shown comes from the response.
- Large data: inputs and outputs are cut in the table and open in the JSON viewer.
  `listExamples` returns whole examples, so its pages stay at 50.


### 7.10 Evaluators

**Purpose.** Define how runs are scored, and try a definition before trusting it.

**Routes.** `/w/$workspaceId/evaluators`, `/w/$workspaceId/evaluators/new`,
`/w/$workspaceId/evaluators/$evaluatorId`

**Operations.** `listEvaluators`, `createEvaluator`, `getEvaluator`,
`replaceEvaluator`, `deleteEvaluator`, `getEvaluatorRevision`, `testEvaluator`,
`getJob`, `listProviderCredentials`, `listEvaluatorRules` (`evaluator_id`), and
`queryRuns` for the test's run picker.

- **LLM judge form:** messages with `{{ path }}` variables, an output schema of 1 to
  20 properties, `comment_field`, model, temperature, max tokens, response format, and
  a credential.
- **Code form:** source (at most 65,536 characters), timeout, memory, feedback keys.
  The form states that this is not a security boundary.
- The kind cannot change after creation. Saving writes the next revision. Earlier ones
  are read by number with `getEvaluatorRevision`, from 1 to `revision`.
- The server validates. A 400 marks `details.field`, and the client does not repeat
  the template grammar.
- **Test** picks a run and calls `testEvaluator` with `wait_seconds: 30`. A 200 shows
  `result.feedback`. A 202 polls `getJob`. A judge's test is a real, charged model
  call, and the button says so. Nothing is stored as feedback. The picker lists root
  runs of a tracing project (Every run also lists the ones inside a trace), by project,
  range and search. The evaluator's page tests the stored definition by `evaluator_id`,
  and is offered only on the current revision, since that is the one it runs. The form
  tests what is typed, before it is saved, with `evaluator`.
- Delete states that the evaluator's rules are deleted too.

**States.**

- Empty: none yet. If no credential exists, an LLM judge needs one first; link to
  settings.
- Loading: standard.
- Error: 404 on a credential. 409 on a taken name.
- Running spans: a test job waits as "Queued" or "Running". The API cannot say whether
  any worker is alive ([S1](#91-screens-the-api-cannot-serve)), so a job still queued
  after `wait_seconds` says a worker must be running.
- Large data: revisions load one at a time, on demand.


### 7.11 Rules

**Purpose.** Attach an evaluator to a project, dataset or experiment, and see whether
it keeps up.

**Routes.** `/w/$workspaceId/rules` and `/w/$workspaceId/rules/$ruleId`

**Operations.** `listEvaluatorRules`, `createEvaluatorRule`, `getEvaluatorRule`,
`replaceEvaluatorRule`, `deleteEvaluatorRule`, `backfillEvaluatorRule`,
`getEvaluatorRuleStats`, `listJobs` (`rule_id`), and for its pickers `listEvaluators`,
`listProjects`, `listDatasets`, `listExperiments`.

The form takes target, evaluator, sampling rate, grace period, enabled, and a filter.
It reuses the Traces filter panel without full-text search, which rules do not allow.
A null filter means root runs only, and the form says so. It also explains that a
project or dataset rule sees runs received from now on (an experiment rule sees every
run of its experiment, past and future), and that Backfill reaches past ones (at most
400 days, not ending in the future). A sampling rate or grace period left empty is
refused rather than sent as the contract's default.

The detail page shows jobs by status, `watermark_lag_ms`, the last tick, and the
backfill's progress. `last_error` stays after later scans succeed, so it reads in
accent only while `last_error_at` is not earlier than `last_tick_at`: a scan that
fails records both at one instant, and a later good scan moves only the tick.

Creating a rule is a form on the list (`?create=true`, with `&evaluator=` when an
evaluator's page opened it), since this screen has two routes. Rules have no sidebar
item ([section 2.5](#25-layout)): the Evaluators list and each evaluator link here. A
stored filter that the fields cannot write back unchanged, such as an `or`, is shown as
stored and saved as stored, unless the user replaces it with fields.

**States.**

- Empty: none yet, and an offer to create one from an evaluator.
- Loading: standard.
- Error: 404 when the evaluator or target is gone. 400 on a backfill range marks the
  field.
- Running spans: a running backfill polls and shows `runs_scanned` and
  `jobs_enqueued`. Rules evaluate only ended runs, so an open run is simply not
  evaluated yet. A backfill `done` with a `stop_reason` reads "stopped early", with
  "The range was not fully scanned" and the reason beside it.
- Large data: rules page by cursor, and jobs link to the filtered job list.


### 7.12 Experiments

**Purpose.** See what a dataset's experiments scored, and run new ones.

**Routes.** `/w/$workspaceId/experiments?dataset`, `/w/$workspaceId/experiments/new`,
`/w/$workspaceId/experiments/$experimentId`

**Operations.** `listExperiments`, `createExperiment`, `getExperiment`,
`cancelExperiment`, `retryExperiment`, `compareExperiments`, `listJobs`
(`experiment_id`), `deleteProject`, and for the form `listDatasets`,
`listDatasetVersions`, `listProviderCredentials`, `listEvaluators`.

List columns: name, dataset, runner, status, examples, error rate, p50, tokens, cost,
then the top feedback averages. The per-example table of one experiment comes from
`compareExperiments` with that single id, which needs no time range and already
carries outputs and feedback. Deleting an experiment is `deleteProject` on its id.

The form takes dataset, version or tag, splits, chat target, evaluators, repetitions
and concurrency. Starting one spends money through the credential, and the button
says so, as does the dialog of Retry, which runs failed items again. `?dataset=` on the
form chooses its dataset, as it filters the list. A name is optional, since the contract
makes one up, and a repetition or concurrency left empty is refused rather than sent as
the contract's default. Choosing a credential fills in its default model unless a model
was typed, and a filled-in model follows the credential.

The feedback columns of the list and of the results are the three keys with the most
entries among what is loaded. A deleted dataset reads `deleted`, since the list has no
dataset names and one read per visible row asks for them. Results have one line per
run, so repetitions are numbered rather than collapsed, and each line links to its
trace. Polling covers the experiment, and the results only until they have a first row,
so a row does not change under the reader; after that they have a Refresh button, as
in 7.13. When a run ends with its table still empty, the results are read once more,
since a short run can end between two polls. The list does not poll, because it is a heavy
read. Jobs are a link to the filtered job list, as for a rule. A head of a table that
cannot be sorted shows all of its text on hover, as its cells do.

**States.**

- Empty: none yet: run one here, or with the SDK's `evaluate()`.
- Loading: standard. List items carry aggregates, so this read can be slow.
- Error: Cancel and Retry apply only to `runner: orrery`, and are hidden otherwise; Retry
  is hidden too once cancelled or once the dataset is deleted, since the server answers 409
  for both. The deletion is known from `stop_reason` being `dataset_deleted`, which only an
  experiment running at that moment gets, or from the dataset's own 404 for one that had
  already ended. A 409 shows its message and reads the experiment and its dataset again, for
  when its state moved under the page. A target error is a result, carried by its run, so it reads
  as an error row, not a failed experiment.
- Running spans:
  - For `runner: orrery`, show `progress`: planned, pending, targets and evaluations
    by status. Poll while running.
  - For the SDK there is no `progress`. Show `example_count` of
    `planned_example_count`, and remember that `status` is derived.
- Large data: per-example rows page as in 7.13. `stop_reason` of `dataset_deleted` is
  stated in words.


### 7.13 Comparison

**Purpose.** Put experiments on one dataset side by side, per example.

**Route.** `/w/$workspaceId/experiments/compare?ids=<id,id>&keys=<key,key>`

**Operations.** `compareExperiments`, `listExperiments` (`dataset_id`) to pick,
`getExperiment` to refresh the band, `getFeedback` for truncated entries, `getExample` for offloaded inputs,
`listFeedbackConfigs` for `is_lower_score_better`.

An aggregates band shows each experiment. Then one row per example: input, reference
output, and per experiment its output and scores. The first id is the baseline, and a
score worse than the baseline reads in accent, since that is what the reader came to
find. Each result links to its trace.

The score columns are the three keys with the most entries, unless `keys` names others.
Turning a key off narrows `feedback_keys`. The known keys are those of the compared
experiments' aggregates and `evaluator_keys`; since `feedback_keys` narrows the aggregates
too, while a list is named the page also reads the comparison once with no keys and
`limit` 1, so every key stays on offer, and a failed read of that says so beside the
toggles. A score compares as its first repetition's
newest entry, the value its cell shows, against the baseline's first repetition's, and a
boolean counts as 1 or 0. A score is worse by `is_lower_score_better`, and until the
feedback configs have answered nothing reads as worse, since the direction is not known.
It says the word beside the number, not only in colour, and a failed result says error
beside its text. Until the feedback configs have answered, Only worse than baseline
cannot be turned on; if they cannot be read the page says so, with Try again, and nothing
reads as worse. A key in the `keys` list is
percent-encoded, so one with a comma survives the URL. A link naming more than ten
experiments is refused before any read, and offers to keep the first ten. Experiments
come from an experiment's Compare link, then Add an experiment, which lists its dataset's
experiments and takes effect on its Add button, since arrow keys on a closed select change
its value. The first id stays the baseline: there is no control to change it.

Only worse than baseline and sorting by a score column work on the loaded rows, and say so
(L13). Under that filter a further page comes only from Load more rows, since the rows it
keeps need not grow as pages arrive and loading on scroll would walk every page; when
nothing is left to show it also offers Clear filters.

**States.**

- Empty: one to ten experiments must be picked. An experiment without a run for an
  example has an empty list and reads "no run".
- Loading: standard.
- Error: a 400 means different datasets, and each id can be removed. A 404 means an id is
  gone: the answer does not say which, so the page reads each with `getExperiment` and
  offers to drop the ones that are gone. When a Refresh fails like this with rows already
  on screen, the rows stay with their stale note and the same offer beside them.
- Running spans: a `pending` result reads running. While an experiment runs, the band
  polls `getExperiment` as in 7.12, and the rows have a Refresh button, so a row does
  not change under the reader. A poll that fails says the band may be stale, and keeps
  polling unless retrying cannot help, as with a 404.
- Large data:
  - Rows are virtualized, and pages may be short, since one stops before 2,000 runs.
  - A cell may hold up to 100 repetitions: show the first, and a count that expands.
  - `truncated` entries load through `getFeedback`, on request, from a run's details.
  - `feedback_truncated` is stated on the page.
  - A null `inputs_preview` means the input is offloaded or the example is gone: Load reads
    the example at the compared version with `getExample`, and a 404 says it is not there.
  - Phone width scrolls the table inside its wrapper.


### 7.14 Review queues

**Purpose.** Let people review runs and threads against a rubric. The API calls these
annotation queues.

**Routes.** `/w/$workspaceId/queues`, `/w/$workspaceId/queues/$queueId`,
`/w/$workspaceId/queues/$queueId/review`

**Operations.** `listAnnotationQueues`, `createAnnotationQueue`, `getAnnotationQueue`,
`replaceAnnotationQueue`, `deleteAnnotationQueue`, `listAnnotationQueueItems`,
`addAnnotationQueueItems`, `reserveNextAnnotationQueueItem`,
`removeAnnotationQueueItem`, `submitAnnotationQueueItem`, and to show and score the
target `getRun`, `getRunPayload`, `getThread`, `listFeedbackConfigs`, `listDatasets`.

**Manage.** Rubric keys come from feedback configs, and `reservation_seconds` is
editable. Item counts come from `item_counts`.

**Review loop.**

1. `reserveNextAnnotationQueueItem` returns an item, or 204 for none left.
2. The page shows the target and a form per rubric item, rendered by its config.
3. Submit sends `completed` with scores, or `skipped` with none, optionally adding the
   run to a dataset, and goes to the next item.

The reviewer's name is optional and kept per browser. Without it, the server records
the caller (`local`, or `api-key:<key id>`). The reservation's end shows as a plain
time. Reserving again renews it. Once a reservation has ended, reserving again can
return another item or none, so a Renew says when that happened and that the answers
typed so far were not kept. A submitted review cannot be resubmitted; corrections go
through feedback, and the item links to them.

**States.**

- Empty: a queue with no items explains how to add them from Traces and Threads. A 204
  reads "Nothing left to review".
- Loading: standard.
- Error: a 409 means another reviewer holds the item or it was already submitted: move
  to the next one. A 404 means the queue, item or target project is gone. A 404 for the
  dataset a copy names keeps the answers and asks for another dataset. It is told apart
  by its message, because the contract gives a 404 no field. A 400 marks the rubric item
  at fault.
- Running spans: a run still open can be reviewed, and shows as in 7.4.
- Large data: items page oldest first, and carry ids only
  ([L7](#92-limits-inside-served-screens)). Payloads follow section 4.7.

**What the plan left open.** A key whose config has gone is answered as free text. A
reviewer's name applies from the next item, because the reservation is held under the
name it was made with. A target that cannot be read can only be skipped, so nobody
scores blind. A number the browser cannot read is refused, because it reports such text
as empty. A result names how many items this visit has handled, so a second "Saved."
reaches a screen reader. A rubric row keeps the value and score text the form has no
control for only while it names the key that text was written for. The screen has no
form to add items: they come from the bulk actions of Traces and the actions of a step
and a thread (sections 7.3 to 7.5).


## 8. Traces without a root

A trace can arrive without its root, and a trace's head is then one of its children: its
status, end, latency and previews are the child's and not the trace's. Each screen reads
the contract's trace facts for this.

- The contract leaves `status`, `end_time`, `latency_ms`, `inputs_preview` and
  `outputs_preview` null, which reads "unknown" and never ok.
- `error_run_count` above 0 reads "n failed" in accent.
- `root_state` reads in `muted` as "root not received yet" for `awaiting` and "no root
  received" for `absent`. `absent` says only that no root arrived. It never reads as a
  failure or a stopped agent, and never uses accent.

| Screen | What it reads |
| --- | --- |
| 7.3 Traces | `queryTraces` through the `TraceRow` view model; a sort other than `start_time` stays on `queryRuns` with `root_only` and says rootless traces are not in that sort. Add to dataset and rules read a run's own payload, and a head's payload is a child's, so bulk actions are off for rootless rows. |
| 7.4 Trace detail | The head from `head_run_id`, and `root_state` and `remote_parent` in `muted` under the header. |
| 7.5 Threads | `rootless_turn_count` and `rootless_error_turn_count` apart from `error_count`; a rootless turn's outcome from `ThreadDetail.rootless_traces`. |
| 7.6 Stats | `rootless_trace_count` and `rootless_error_trace_count` beside the run counts, never added in. |
| 7.8 Settings | The running experiments of `details.experiment_ids` on a credential delete 409, linked. |
| 7.11 Rules | `done` with a `stop_reason` means the range was not fully scanned, and the page says so. |
| 7.12 Experiments | Retry hidden for an experiment whose dataset was deleted, and the 409 handled if that happens under the page. |

## 9. Gaps

Named here so nobody invents an endpoint. Each needs a contract change first, in
`api/openapi.yaml` under [ADR 0010](adr/0010-checked-in-contracts.md).

### 9.1 Screens the API cannot serve

| Id | Missing screen | Why | What the UI does |
| --- | --- | --- | --- |
| S1 | Worker and queue health | No operation says whether a worker is alive or how deep the queue is overall | Shows job status, and says a worker must be running when a job stays queued |
| S2 | Server status and capabilities | `/api/v1` has no way to read the auth mode, version or whether a master key is set. `/readyz` and `/langsmith/info` exist but are other surfaces | Infers from 401, 403 and 503 |
| S3 | Members and roles | No user model before SSO | Nothing |
| S4 | Organization and cross-workspace views | No organization principal or list | Workspace list only |
| S5 | Workspace deletion | No operation | Nothing |
| S6 | Worker tokens | `orrery admin` only | Nothing |
| S7 | Retention settings | Not specified (architecture open question 15) | Nothing |
| S8 | Workspace-wide feedback | `listFeedback` needs a run, trace, project or thread | Feedback is per project |
| S9 | Spend by evaluator or rule | `usage` is per job, with no aggregate | Totals appear only in the `evaluators` project's stats |
| S10 | Saved views | No storage for them | The URL is the saved view |

### 9.2 Limits inside served screens

| Id | Screen | Limit | What the UI does |
| --- | --- | --- | --- |
| L1 | Sign-in | No login or session endpoint; the cookie in architecture section 7 is an open question | Key in `sessionStorage`, section 4.2 |
| L2 | Traces, threads | No total count for a filtered query | Shows the loaded count |
| L3 | Traces, rules | No list of a project's tags, metadata keys, models or run types | Free text fields |
| L4 | Traces | `TraceQuery` sorts by `start_time` only | Other sorts use `queryRuns` |
| L5 | Trace detail | Runs past the first 50,000 cannot be read in a tree | Says so; `getRun` still opens one by id |
| L6 | Threads | `ThreadQuery` has no filter or sort beyond time and search | Those two only |
| L7 | Review queues | Items carry ids, not names or previews; no way to release a reservation or list one's own | One `getRun` per visible row, bounded; a reservation ends by expiry or skip |
| L8 | Projects | No per-project counts, only `last_run_start_time`; a stats read per row would be heavy | Shows the last run only |
| L9 | Feedback | No time range or score filter on `listFeedback`; entries carry no run name; `POST /feedback` records no author, unlike a queue review | Shows ids and links; filters by key and source |
| L10 | Stats | Feedback has totals, no time series | A table, not a chart |
| L11 | Datasets | No search over examples, no diff between versions, no attachment upload on `/api/v1` | Filter by split; attachments are download only |
| L12 | Experiments | `listExperiments` has no name or status filter | `dataset_id` filter only |
| L13 | Comparison | Rows are in example id order, with no sort or filter by score or change | Sorts and filters loaded rows only, and says so |
| L14 | Live data | No push channel | Polling, section 4.6 |
| L15 | Threads | A thread id of `.` or `..` cannot be reached: a URL parser collapses dot segments even when percent-encoded, so `getThread` and the route address another path | Nothing special: such a row's link goes elsewhere. Needs a contract decision on what a thread id may be |

## 10. Operation coverage

Every operation of the contract has a home, except the five worker ones, `deleteReplay`
and four administrative ones with no screen: `getRedactionPolicy`, `setRedactionPolicy`,
`deleteTraces` and `getTraceDeletion`. A screen's list in section 7 is the full detail.

| Tag | Operations | Screen |
| --- | --- | --- |
| Workspaces | `listWorkspaces`, `createWorkspace`, `getWorkspace`, `updateWorkspace` | 7.1, 7.8 |
| Projects | `listProjects`, `createProject`, `getProject`, `updateProject`, `deleteProject` | 7.2 |
| Runs | `queryRuns`, `getRun`, `getRunPayload`, `getRunAttachment` | 7.3, 7.4 |
| Traces | `getTrace`, `queryTraces` | 7.4, 7.3 |
| Threads | `queryThreads`, `getThread` | 7.5 |
| Stats | `getProjectStats` | 7.6 |
| Feedback | `listFeedback`, `createFeedback`, `getFeedback`, `updateFeedback`, `deleteFeedback` | 7.3, 7.4, 7.7 |
| Feedback configs | `listFeedbackConfigs`, `putFeedbackConfig`, `deleteFeedbackConfig` | 7.8 |
| Datasets | `listDatasets`, `createDataset`, `getDataset`, `updateDataset`, `deleteDataset`, `listDatasetVersions`, `putDatasetTag`, `deleteDatasetTag` | 7.9 |
| Examples | `listExamples`, `createExamples`, `createExamplesFromRuns`, `getExample`, `updateExample`, `deleteExample`, `getExampleAttachment` | 7.3, 7.4, 7.9 |
| Experiments | `listExperiments`, `createExperiment`, `getExperiment`, `cancelExperiment`, `retryExperiment`, `compareExperiments` | 7.12, 7.13 |
| Evaluators | `listEvaluators`, `createEvaluator`, `testEvaluator`, `getEvaluator`, `replaceEvaluator`, `deleteEvaluator`, `getEvaluatorRevision` | 7.10 |
| Evaluator rules | `listEvaluatorRules`, `createEvaluatorRule`, `getEvaluatorRule`, `replaceEvaluatorRule`, `deleteEvaluatorRule`, `backfillEvaluatorRule`, `getEvaluatorRuleStats` | 7.11 |
| Annotation queues | `listAnnotationQueues`, `createAnnotationQueue`, `getAnnotationQueue`, `replaceAnnotationQueue`, `deleteAnnotationQueue`, `listAnnotationQueueItems`, `addAnnotationQueueItems`, `reserveNextAnnotationQueueItem`, `removeAnnotationQueueItem`, `submitAnnotationQueueItem` | 7.14 |
| Replays | `createReplay`, `listReplays`, `getReplay` | 7.4 |
| Provider credentials | `listProviderCredentials`, `createProviderCredential`, `getProviderCredential`, `updateProviderCredential`, `deleteProviderCredential`, `testProviderCredential`, `chatWithProviderCredential` | 7.8, 7.4 |
| API keys | `listApiKeys`, `createApiKey`, `revokeApiKey` | 7.8 |
| Model prices | `listModelPrices`, `createModelPrice` | 7.8 |
| Jobs | `listJobs`, `getJob`, `retryJob`, `cancelJob` | 7.8 |

## 11. Differences from architecture section 12

**Waterfall bars.** Section 12 originally drew them on a canvas, so that traces with
tens of thousands of runs stay responsive. This plan puts each bar in its virtualized
row, because a step's name, bar and time share one row: only the visible bars exist,
which serves the same goal and keeps rows focusable. No ADR decides this:
[ADR 0002](adr/0002-rust-data-plane-python-eval-workers-react-ui.md) mentions canvas
only in passing, when it rejects Solid and Svelte.

It held up. On a synthetic 50,000-step trace of a throwaway harness (not in this
repository, as for the table figures of section 2.5), with the built UI in headless
Chromium on a shared arm64 server at a load average of 27: 43 rows in the DOM at
1360 px and 30 at 390 px; 120 px per frame scrolled at 16.7 ms p50 and 16.7 ms p95
with 0 of 481 frames over 33 ms at either width; 4,000 px per frame, like dragging
the scrollbar, at 16.7 ms p50, 16.8 ms p95 and 2 of 465 frames over 33 ms at 1360 px,
and 16.7 ms p50, 33.4 ms p95 and 11 of 397 frames at 390 px. The page opened in about
0.75 s with its row list prepared in the Web Worker. Section 12 now says rows; the
canvas stays unbuilt.

**Things section 12 leaves open** that this plan settles: the phone layout, the
polling intervals, the 2,000-run threshold for the tree's Web Worker, and how a key is
held in the browser until its open question is answered.

## 12. Definition of done

A screen is done when, at its commit:

- `just check` passes.
- Vitest with Testing Library covers each of its five states against a fake `fetch`
  typed by the generated types. No real model or key is involved.
- It works at 360 px with no horizontal page scroll, by keyboard alone with a visible
  focus ring, and in both themes.
- Every text and surface pair it uses is in the contrast test.
- It uses only the tokens of section 2.2, and shows accent only for attention.
- This document and the architecture status table say what is now built.
