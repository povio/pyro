# Pyro Studio: the design and build tool on Pyro

Status: draft, rewritten 2026-12-04 around the workspace model. Product name: **Pyro Studio**,
an **ABE: Agentic Builder Environment**.

## What changed and why

The first prototype had one page per mode. The modes did not share a model: each invented its
own tickets, prices, routes and people, and nothing followed the branch you were on. This
version is organised around the **workspace** (one branch, in its own worktree, with its own
running app and local database), and every mode shows the current workspace. No earlier
decision is dropped; each is restated in workspace terms.

## 1. What it is and who it is for

Pyro Studio is an **ABE, an Agentic Builder Environment**: one tool where product, design,
development and QA build an app together with agents. It is not tied to one app template and it
is not a website builder: the source of truth is the app's code repo. Studio runs the app's dev server, renders the real app on a canvas with Pyro, and
turns visual edits, agent work, plans and tests into files in that repo. The core is
framework-agnostic; **React + Tailwind come first**. It is for designers and developers
equally, with product and QA in the same project (section 7).

Not in scope for v1: a design-file format, vector drawing, hosting or a CMS, and live
multi-user editing (teammates share through GitHub, Boards and Robodev).

### Why Pyro

- Real engine on the canvas: the app's own HTML, CSS and JS, with Chrome parity.
- Many live frames: sizes, themes and app states side by side. Fork mode (copy-on-write
  snapshots) branches an app's loaded state cheaply.
- Engine-level inspection: DOM, cascade, layout boxes and hit testing in-process (`pyro-dom`
  layout, `pyro-cdp/src/engine/blitz_geometry.rs`), no CDP round trips.
- Deterministic pixels: visual diffs between edits, pull request captures (reftest and Shippy
  tooling).

### What Studio needs from a project

Any web app in a git repo whose dev server Studio can start. Vite + React + Tailwind is the
first-class stack; the core is framework-agnostic and other stacks come through adapters.

- **Starts the app the project's way,** once per workspace: its own dev script, on a free port.
  A seeded sign-in user, when the project has one, becomes the first signed-in State.
- **States from the API contract:** when the project has an OpenAPI description, Studio offers
  typed response overrides per endpoint (empty list, 500, slow, a specific record) instead of
  hand-written mocks. With Robodev linked, data can be snapshotted per State.
- **Tokens from the theme file:** the project's theme file (for example Tailwind's `@theme` in
  `theme.css`) is read and written in its own format.
- **Agents follow the project's rules:** the assistant loads the repo's own skills, rules and
  check commands next to Studio's, so generated screens and resources match the project.
- **Mobile:** web frames first; native screens through a web target later.

## 2. The model

The short form of [`studio/model.md`](studio/model.md), which is the authority.

**The one rule: everything you see is "of the current workspace".** Only the projects home and
Overview look at the whole project.

| Noun | What it is |
|---|---|
| **Project** | One app repo opened in Studio: a GitHub repo and a local folder |
| **Workspace** | One branch in its own worktree on your machine, with its own running app and (when Robodev is linked) its own local database |
| **Base** | The default branch (`main`): you can look, click through and test, but not edit |
| **Ticket** | A Povio Boards card. It has at most one workspace |
| **Thread** | A conversation with an agent working in one workspace: local (Claude Code, Codex) or cloud (Robodev) |
| **Plan** | A ticket's change plan, by layer: a file in `.pyro-studio/plans/` on its branch |
| **Screen · state · size** | A route · a named situation it can be in · phone, tablet or desktop |
| **Change · commit** | One edit by you or an agent · a saved group of edits |
| **Pull request** | A workspace shared for review |
| **Test plan · test run** | Plain-word steps mapped to Playwright code, in `tests/e2e/` on the branch · one execution on one branch at one commit |
| **Environment** | A running backend on Robodev: local (one per workspace), preview (one per pull request), staging, production |
| **Variant** | A child workspace for trying an alternative: a branch off the parent's branch |

### Workspaces

- Starting work on a ticket (planning it, building it or handing it to an agent) creates its
  branch and workspace, moves the card to In Progress and records the branch on the card. Work
  without a ticket gets a scratch workspace, which can join a ticket later.
- Branch names say what they are: `studio/acme-151-bulk-invites` (ticket),
  `studio/pricing-polish` (no ticket), `robodev/acme-163` (cloud agent), `variant/dense-cards`
  (variant).
- Base is read-only: the first edit on `main` asks "Start a branch for this change?" and
  carries the edit over.
- A workspace runs *local* (a worktree and dev server on your machine, full editing), as a
  *preview* (a teammate's branch, seen without a checkout) or in the *cloud* (a Robodev
  agent's branch: you see its plan, messages, pull request and preview).
- Switching is instant and safe: nothing is stashed, unsaved edits stay, agents and dev
  servers keep running. The switcher lists each workspace's ticket, branch, unsaved count,
  agent status and pull request. The top bar shows where you are and how far the branch is
  ahead of or behind base.

### What the buttons mean

| Button | Git, and what else happens |
|---|---|
| **Start work** | New branch from base, worktree and dev server. Card to In Progress, branch recorded on the card |
| **Save** | Commit on this branch (message written for you, editable). After the first Share, Save also pushes |
| **Share** | Push and open a pull request to base, with before/after captures. Robodev creates the preview; card to Review |
| **Sign off** | Approve and squash-merge into base. Workspace removed (worktree, dev server, local database); card to Done. Warns about pending checks, failing tests and planned items not built |
| **Send back** | Nothing merged. The agent or owner gets your note; card back to In Progress |
| **Park** / **Resume** | Branch kept. Park frees the worktree and dev server; Resume brings them back |
| **Update from main** | Merge base into this branch, when base has moved. A conflict is listed in plain words; the agent proposes a resolution and you confirm |
| **Pull** | Fetch a teammate's commits on this branch |
| **Open locally** | A worktree of a teammate's or a cloud agent's branch; it becomes local for you |
| **Discard** | Throw away unsaved changes, or delete the branch. Asks first |

Each agent turn ends in a commit on the workspace's branch; your own edits stay unsaved until
Save. Git words are never the label; a branch name or commit id may show as detail.

### Who sees what

Studio has no server of its own. Shared with the team: branches, commits,
pull requests and checks (GitHub); cards, comments and cloud agent runs (Boards); preview,
staging and production (Robodev); everything in `.pyro-studio/` once committed. Only on your
machine: unsaved edits, local agent threads, worktrees, dev servers, local databases and view
state.

### Now · Planned · Built, and addresses

Now · Planned · Built means the same everywhere. *Now* is base where this branch last met
it, *Planned* is Now with the plan applied, *Built* is this workspace, and *drift* is where
Planned and Built differ. Every address names the project and the workspace
(`#/p/<project>/w/<workspace>/<mode>`), so switching mode cannot lose the branch.

## 3. The modes

One app, one top bar. A mode is a view of the current workspace: switching mode never changes
the workspace, and switching workspace changes what every mode shows.

| Mode | Scope | For | Shows |
|---|---|---|---|
| **Projects** | Everything | Everyone | Your projects; add by folder, GitHub clone or Robodev project |
| **Overview** | Whole project | Everyone, leads | Every ticket with its Studio state, across all branches. Opening a ticket switches to its workspace |
| **Build** | Workspace | Product and development | The ticket's brief, plan, chat with the agent, changes, and Now · Planned · Built |
| **Design** | Workspace | Design | This branch's screens as a canvas, with layers, inspector and tokens; variants of anything on it, drawn beside the original |
| **Test** | Workspace | QA | This branch's test plans; runs stamped with branch, commit and target (section 4) |
| **Demo** | Workspace | Product, design, sales | This branch's demos: walkthroughs played live or exported as narrated videos (section 4) |
| **Backend** | Workspace | Development, ops; Robodev-linked projects only | This branch's schema and migrations, its local database, its preview; staging and production read-only (section 4) |

Product and Build are one mode (Urban, 2026-12-03): planning and building are the same work
item at different stages. **How the modes connect:** a card on Povio Boards → Start work
creates its workspace → Build (brief, plan, approval) → an agent thread commits on the branch
→ Design shows that branch's screens → Test runs its acceptance criteria → Share → Sign off →
Overview shows it all per card.

### Projects

- **Projects home:** a library with folders (drag projects in, pin, rename), recent, "waiting
  for review", live thumbnails rendered by Pyro, and an accounts strip (Claude Code, Codex,
  GitHub, bun status).
- **Add a project:** a local folder, a GitHub clone, or a **Robodev project**. With Robodev
  connected (`robodev auth`, Povio org), open an existing project or create a Robodev Lite
  project (name, `*.robodev.povio.dev` address, starter); Studio clones its repo and every
  Share also deploys a preview link. Without Robodev the option offers to connect it.
- **Cloning** signs in once through the GitHub CLI device flow (`gh auth login`, code shown in
  the app, approve in the browser), then a repo picker by org with detected stacks.
- **Setup is one progress list:** clone, detect the stack, `bun install`, add `.pyro-studio/`
  and the Vite plugin, start the dev server, open three frames. The added files go on a
  `studio/setup` branch: a scratch workspace that reaches base through Share and Sign off.

### Overview

- **Waiting for you:** local threads that need an answer, cloud agent runs that need a plan
  approval or an answer, pull requests where your review is requested (design reviews
  included), your tickets ready to sign off, your branches that conflict with base, and
  untriaged errors. Each opens the ticket's workspace in Build.
- Tiles for agents running, open pull requests and failing tests.
- Board (real columns, drag to move), Table (sortable) and Milestones (progress, release
  readiness) views. Every card shows its Studio state: plan, agent, branch, pull request and
  checks, preview environment, E2E, design review, and any overlap with another branch.
- Filters: mine, milestone, type, priority, assignee, needs attention.

### Build (Product merged in)

Build shows the current workspace's ticket; a ticket not yet started is shown on base, with
Start work.

- **Left:** work items by column, with filters (mine, milestone); picking one switches
  workspace. **Map:** generated diagrams of this branch (sitemap from the router, user flows
  from screen links and demos, data model from `robodev/database.ts`) with Now · Planned ·
  Compare, and a freeform whiteboard that can hold live screens.
- **Chat (default tab), messaging first:** plain messages and replies, and one collapsed work
  summary per agent turn ("4 files · tests pass · migration added"), tied to its commit. It
  opens to plan steps, files, diffs and commands, then to the raw tool log. Agent questions
  and plan approval are chat cards with buttons; Boards comments are interleaved.
- **Brief:** problem, goal, stories, acceptance criteria (from the card); *Draft tests from
  criteria*.
- **Plan** and **Compare:** the change plan, database planning and Now · Planned · Built
  (section 4); quick screens on scratch routes (`/__studio/drafts/<slug>`) built from the
  app's components.
- **Right:** live preview of this workspace (before/after/split, phone/desktop). *Details*
  opens Changes, Terminal and Files, collapsed by default because Build is for everyone.
- **Actions:** Start work (local or Robodev agent), Approve the change plan, Run related
  tests, Share, Sign off, Send back, Park.

### Design

The canvas of the current branch; Save commits on it. Where the workspace is not editable, the
first edit says why and offers the way in: a branch on base, Open locally on a teammate's or a
cloud agent's branch, Resume on a parked one.

- **Pages like Figma.** As many canvas pages as designers want ("Pricing", "Pricing · all
  states", "Checkout flow", "Explorations", "Release 2.4 review"), each with any number of
  frames, sections and notes. A frame is a route at a size in a State. "New screen" creates a
  real route in the app through the assistant (for example `src/pages/Checkout.tsx`). Pages
  are files (`.pyro-studio/pages/*.page.ts`), so each branch has its own canvas.
- **Canvas basics, like Figma.** Screens sit freely on an infinite canvas: drag to move (10 px
  snap), marquee and Shift to multi-select, copy, cut, paste and duplicate (also across pages
  and projects), delete, arrow-key nudge, select all, zoom about the cursor, pan with Space or
  the Hand tool, fit (Shift+1), zoom to selection (Shift+2). **Connect** screens with labelled
  links (drag a screen's handle, or the Connect tool; links attach to the nearest sides with
  arrowheads and are visual helpers for flows), add **sticky notes**, drop comments.
- **Screens as grids.** A screen is one route laid out as a grid: sizes are columns (P / T / D
  add them to the right), States are rows (+ State adds one below). Neighbours move out of the
  way. A page-wide filter shows only some sizes everywhere.
- **States belong to frames.** Every frame carries a state chip (Default, Signed in, Error and
  so on); change it per frame, or apply a State from the library to all frames. A "states
  matrix" page shows one screen in every state side by side.
- **Layers follow the frame's State.** The layer tree is that of the selected frame in its
  State. Nodes that exist only in some States are marked ("varies by state", greyed when
  absent), swapped components show their real name (`ErrorBox` instead of `PlanGrid`), and
  the selected element shows how it looks across all States (as designed, label changes, not
  rendered). Forced `:hover`, `:focus`, `:active` and `:disabled` sit next to it.
- **Drag to select.** A marquee selects every element inside it (Shift-click adds or removes).
  The inspector shows shared and mixed values with all source files, edits apply to all, and
  Cmd K sends every selected element and its file to the assistant as starting points.
- **Review on the canvas.** A shared pull request carries before/after captures, the visual
  diff, the re-rendered demo video and flow test results. Its comments appear pinned to the
  elements they mention.
- The right panel (Design · Tokens · Code), live frames, demos and variants: section 4.

### Cmd K spotlight (every mode)

- One palette instead of separate assistant panels: *Go to* (cards, screens, states, demos,
  tests, tables, routes, files), *Actions* (every action-bus command), and always *Ask
  Claude: …* as the last row.
- Results are of the current workspace; picking a card or another workspace switches to it.
- Context chips carry the selection and page. Small asks answer in place, in the current
  workspace; bigger ones offer *Continue in Build* on the ticket's chat. On base, an ask that
  would edit offers a branch first.
- Voice by holding the mic or Fn.

## 4. Capabilities in depth

### States: overrides, pre-fill, copy/paste, flows

Designers' core need: put the app in a given state quickly, reuse it, and link states into
flows. A **State** is a first-class, serializable object: a file in `.pyro-studio/states/` on
the branch (a State added for a ticket reaches base with that ticket), and JSON on the
clipboard.

| Part | Examples | Pyro today |
|------|----------|------------|
| Network overrides | API returns 3 items / empty / 500 / slow (loading skeleton) / held | `Pyro.run` mocks: match, delay, fail, passthrough + patch, hold/release (`engine/mocks.rs`) |
| Storage and auth | cookies, localStorage, IndexedDB, logged-in user | cookies (`engine/storage.rs`), fork profiles load an app once with its storage |
| Environment | viewport, DPR, dark mode, locale, time zone, frozen clock, geolocation, permissions, sensors | emulation, `virtual_time.rs`, `permissions.rs`, `sensors.rs` |
| UI state | form values filled, element forced `:hover`/`:focus`/`:open`, scroll position, dialog open | input dispatch; forced pseudo-states and scroll are new work |
| Steps | "click Add to cart ×3", recorded from the canvas | Playwright-style driver exists; recording is new |

- **Overrides layer:** a State is a base State plus overrides, so "Checkout, error" is
  "Checkout" with one mock changed. Editing the base updates every derived State.
- **Pre-fill is a fork:** a State is materialized once per workspace as a fork snapshot of its
  running app; every frame showing it starts from that snapshot (fork mode already chains
  snapshots: a profile with `base: <id>`).
- **Copy/paste:** copy a State, or one part such as its mocks, from a frame; paste it onto
  another frame, into another workspace or into a teammate's project.
- **Connect into flows:** link an element in State A (the "Pay" button) to State B → a flow
  graph on the canvas (prototype links, but each node is the real app). Playing a flow runs
  the steps; the graph exports as Playwright tests and visual-regression baselines.

### Demo: guided walkthroughs and feature videos

Demo is its own mode, next to Test (Urban, 2026-12-04; it began as Tours inside Design).

A **Demo** is an ordered list of steps on top of States, built on the canvas. The same data
drives an in-tool guided demo and a narrated video through the `feature-video` skill (Robodev,
`script.json` → 4K + 1440p MP4 with chapters, captions and several narration languages). Demos
are files on the branch: a demo changes with the feature it explains, and plays against the
workspace it is opened in.

| Demo step field | Meaning | Maps to `feature-video` |
|-----------------|---------|-------------------------|
| State | screen + profile (user, role, data) + overrides; steps may jump between screens and profiles | one capture per step, `page` groups steps on the same screen (camera pans instead of zooming out) |
| Focus | optional: tagged element(s) the step is about | `region` = union of the elements' boxes (Pyro bounding boxes, device pixels) → close-up + dimmed surround |
| Overlay | per demo or step: none / highlight / spotlight | videos use the close-up + dim from `region`; live demos default to none |
| Action | optional: click/type/wait to go from the previous step to this one | captured before and after → two scenes with the same `step` |
| Label | short chapter title | `step: "N · Title"` |
| Narration | per-language text (viewer-facing) | `text: { en, sl, … }`, `languages` |
| Notes | designer's internal narration or speaker notes, not voiced | kept in the demo, not exported |
| Cards / sounds | intro card, logo, product sounds | `card`, `sub`, `logo`, `sound` |

- **Demos at scale.** A library, not a short list: folders (Onboarding, Billing, Release
  notes, Sales demos, Support and so on), search, status per demo (up to date, stale since a
  design change, rendering), languages, length, bulk "re-render stale". A demo opens into its
  own editor. Files: `.pyro-studio/demos/<folder>/`.
- **Tagging survives code changes.** Focus targets are stored as the source tag
  (`data-pyro-src` or a stable id) with an accessible-locator fallback (role + name), not
  pixel rectangles, so a demo re-resolves after a redesign.
- **Videos never go stale.** "Re-render demo" replays every step against the branch's current
  build, captures with Pyro (`browser_take_screenshot` and bounding boxes at the device scale
  the skill expects), writes `script.json` and runs `render.mjs`. It can run in CI on every
  release. Two video modes: narrated stills with camera moves (`feature-video`), and live
  motion recordings with a visible pointer (Pyro screencast).
- **Narration is pluggable.** Default: the skill's edge-tts voices. Slots for the team's own
  tool (another TTS, or a recorded voice-over per step): the exporter writes text and timing,
  the provider produces the audio.
- **Overlay is optional.** A live demo is mostly the presenter driving the real app: the demo
  switches screens, profiles and states and shows the speaker notes, with no overlay by
  default. The spotlight mainly serves videos. Steps without focus are fine (whole-screen
  scenes).
- **In-tool playback.** The same demo plays live in the tool (or an embeddable player in the
  app), so designers review the flow before rendering.

### The assistant, agent threads and variants

Claude Code or Codex is always one shortcut away (Cmd K). A **thread** is a conversation with
an agent working in one workspace. Local threads run Claude Code (Claude Agent SDK) or Codex
(Codex SDK / `codex app-server`) in the workspace's worktree, the way T3 Code already drives
both, next to the live Pyro preview. Cloud threads are the card's own Robodev agent run on
Boards: plan → approve or request changes → questions → pull request → sign off or send back.
Both show in the same chat with the same buttons.

- **The agent can do everything the user can.** Every user action (select, edit style, set a
  State, start a variant, play a demo, Save) is a typed command on one **action bus**. The UI
  calls it; the Studio MCP exposes the same commands as agent tools. Each command is logged
  with its author (user, Claude, Codex) and shown live on the canvas, so agent traffic is
  visible and reversible.
- **Undo and redo everywhere** (Cmd Z / Cmd Shift Z), for every command from the user or an
  agent: style and token edits, state switches, kept variants, interactions. The history
  belongs to the workspace and survives reloads.
- **Starting points, not fences.** Each request says where to start: the selection's
  `data-pyro-src` file and line, its component, the matched CSS rule or Tailwind classes, the
  current State and route. That makes targeting fast; the agent may still read and edit other
  files.
- **Studio MCP server,** identical for Claude Agent SDK and Codex: read the selection, list
  and apply States, capture a frame, pixel-diff two frames, apply EditIntents, plus the
  existing Pyro MCP browser tools. The agent loops edit → HMR → Pyro capture → compare until
  it matches the target.
- **Traffic handling.** One queue per workspace: agent commands and user edits are serialized;
  conflicting edits to the same element pause the agent and ask. Long runs stream progress
  into the chat and the thread list. Permission modes per request (read only, edit, run
  commands).
- **Skills are code.** Studio ships skills for variants, states, demos and tokens in
  `.pyro-studio/skills/`; teams share and extend them through the repo.
- **Voice (speech to text).** Hold Fn, or click the mic, and talk. Transcription runs
  on-device (Whisper via whisper.cpp, or macOS Speech) and fills the prompt, which you can
  edit before sending. It is only an input to the shared prompt, so it works the same for
  Claude Code and Codex.

**Variants.** Designers ask for variants ("change this into that", "three options"). A variant
is a child workspace: a branch off the parent's branch (`variant/dense-cards`) with its own
worktree, dev server and frames, shown on the canvas next to the original.

- **A skill, not a screen.** No "duplicate and prompt" UI: the assistant calls its `variant`
  skill when asked ("try this as a variant", "give me three options"). Small edits apply in
  the current workspace. Variants are named; the branch stays secondary detail.
- **"From this to this."** The prompt carries the selection (elements, their `data-pyro-src`
  locations, computed styles), the current State, a capture of the "before", and an optional
  target (another frame, a screenshot, a Figma export).
- **On the canvas, not in a separate view** (Urban, 2026-12-04). Select anything (an element, a frame, a screen, several) and make a variant of it from the context menu, the inspector or Cmd K. It is drawn beside the original as a labelled group, from its own branch, with Keep, Park, Discard and Open; Open switches into it to edit. Several variants of one thing line up side by side.
- **Review and land.** Side by side with the original, with Mark changes; several variants of one prompt can run
  in parallel. Keep squash-merges the variant into the parent's branch, Discard deletes its
  branch, Park keeps the branch and frees the worktree. Cleanup is automatic, a variant never
  blocks saving in its parent, and kept variants that conflict are resolved by an agent into a
  new variant to review.
- **Two tiers.** *Live variants:* style and text EditIntents on the running page; no files, no
  dev server. *Code variants:* agent or structural changes, as a child workspace. Promoting a
  live variant writes it to code.
- **AI needs no AST write-back.** The agent edits source itself, so AI variants can ship
  before the write-back phase. Manual and AI edits share the EditIntent log, so an agent can
  also turn a designer's live tweaks into a clean commit.

**Where this leads (an ADE):** threads, worktrees, terminal, diff review, pull requests and
demos in one app, the canvas being the live view of every workspace.

### Change plans and database planning

- **The plan is a file on the ticket's branch,** one per ticket in `.pyro-studio/plans/`. So
  planning is work on a branch: starting a plan starts the workspace, a teammate reviews a
  pushed plan without checking it out, and the approval is recorded in the file.
- Planned changes are grouped by layer (data, API, routes, flows, screens, tests), each an
  add, a change or a remove.
- Generated diagrams (data model, sitemap, flows) switch between **Now**, **Planned** and
  **Compare**; Compare marks added, changed and removed parts.
- **Database planning** in Build's Plan tab: add tables, fields and relations, or rename and
  remove them, on the Planned data model. Checks warn about risky changes (a required field on
  a table with rows, a field an API still uses); row counts come from Robodev; a read-only
  migration preview and the impact on APIs, screens and tests sit next to it.
- **Compare** on a work item: every affected screen as Now next to Planned, with numbered
  callouts for each change; once something is built, Now · Planned · Built.
- **A thread carries its plan.** Plan items tick off as the agent edits `database.ts`,
  generates the migration and adds routes and screens. Drift (built but not planned, planned
  but missing) is flagged before Sign off.

### Inspector and design tokens

- **Inspector modelled on real design tools.** A Figma-style properties panel: Design / Code
  tabs; Frame (W, H, sizing); Auto layout (direction, gap, padding, 3×3 alignment); Appearance
  (opacity, radius); Fill, Stroke, Effects; every value shows the token it uses (`primary`,
  `radius-lg`, `p-6`). Scope switch: *this instance* or *all instances of the component*
  (edits the component once).
- **Borrow from OpenPencil** ([open-pencil/open-pencil](https://github.com/open-pencil/open-pencil),
  MIT except its Cloud server, Apache-2.0): Vue 3 + Reka UI + Tailwind 4, Tauri v2, Taffy
  layout, a headless Vue SDK and an MCP server, and it keeps a Blitz fork in its org. Its
  properties panel, field and paint controls are the reference for ours; MIT lets us reuse
  components with attribution. Studio's UI is React with its own kit (section 6), so the panel
  patterns are ported to React, not reused through the Vue SDK.
- **Design tokens tab (T).** All tokens of the app in the right panel (Design · Tokens ·
  Code), never covering the canvas, grouped like the Povio UI configurator (Colors,
  Typography, Spacing, Radius, Sizing, Effects): colour ramps, semantic colours, font roles and
  type scale, spacing scale, radii, shadows, light/dark, with a usage count per token.
- **Works without the configurator.** Tokens are read straight from the app's CSS (Tailwind v4
  `@theme`, `:root`, `.dark` custom properties, the same model as `@povio/ui-configurator`'s
  `parseThemeCss`) or from a Tailwind config. When the configurator is present, its component
  settings (CVA variants, defaults) show up too and saves go through its format.
- **Before and after.** Compare token edits on the canvas: Before, After, or Split (each frame
  shows the old tokens on the left half and the new on the right), with a list of changed
  tokens (old → new) and Pyro's pixel diff of each frame.
- **Global editing.** Changing a token updates every frame and every State of the workspace
  live. Save writes the changed lines to the theme file: one reviewable diff, committed on the
  current branch. Component scope does the same for a component's styles. Agents can do it too
  through the action bus ("make the brand purple and corners softer").

### Live frames: interact and reset

- **Frames are live pages, not pictures,** of the current workspace's running app. In *Select*
  mode (V) clicks select elements. *Interact* mode (I, or hold Space) passes clicks, typing,
  hover and scrolling to the app through Pyro's input path, so links, forms and menus work in
  every frame.
- **Reset to state.** Anything done in Interact mode (navigation, typed text, toggles, opened
  menus) can be thrown away with one action: *Reset to state* (Cmd Shift R) restores the frame
  from its State's fork snapshot in milliseconds. The canvas shows how many interactions
  happened since the State; switching States resets too. Interactions never become source
  edits unless recorded as steps, so they also work on base and on a teammate's branch.

### Pyro E2E for QA

Tests live on the branch: tests drafted for a ticket travel with its pull request. A run is
always "these tests, on this branch at this commit, against this target", and says so.

- **Plans in plain words.** QA writes steps as sentences ("Start signed in as a Starter user",
  "Choose the Pro plan") or asks AI to draft a plan from a description, a ticket's acceptance
  criteria, the project's flows and demos, or the code. Each step maps to one line of
  Playwright-compatible code (`@povio/pyro/test`), saved in `tests/e2e/<folder>/`.
- **View:** a plan library with folders, search and status (pass, fail, flaky with failure
  rate); a plan shows its readable steps next to the generated code.
- **Scrub:** every run is recorded per step: a DOM snapshot and capture of the real app,
  network calls and console errors on a timeline. A filmstrip and slider move through it like
  a video, in any size.
- **Play:** runs start from State fork snapshots, so replays take milliseconds. Play one plan
  live, step through it, or run all plans in several sizes in parallel, against the
  workspace's own app and local database or the preview of its pull request.
- **Fix:** a failing step explains its cause (for example a locator that changed, and the
  commit that changed it). The assistant offers *Update test*, *Fix the app instead* (a
  variant), or *Mark flaky*. A fix is an ordinary change on a branch: on base it starts one,
  or goes to the workspace of the ticket that already covers it.
- Builds on Pyro's Playwright drop-in, virtual time (frozen clocks), network mocks and
  profiles for multi-user steps.

### Povio Boards (connected by default)

- Sign in with the Povio account; the project's board is linked once
  (`.pyro-studio/boards.json`). The real model: board (key) → columns (statusGroup todo / in
  progress / done) → cards (`ACME-142`: title, HTML description, priority, type
  bug/feature/error/plan, assignees, threaded comments, attachments, related and blocked-by
  links, roadmap Phase → Milestone, environments). No sprints or story points; milestones and
  custom fields cover that.
- **A work item is a card.** Its description and comments feed the brief. Ideas started in
  Studio become cards: a scratch workspace can be attached to a card or turned into one.
- **Studio moves cards as work progresses** (Start work → In Progress, Share → Review, Sign
  off → Done) and posts the pull request, preview URL and test results back as comments.
- **Two kinds of agent thread on a card,** local and Robodev cloud (above). The whole board
  sees a cloud thread; a local thread stays on the machine that runs it.

### Robodev backend

Backend mode exists only when `robodev/.robodev` exists and the user is signed in. It follows
the workspace: each local workspace has its own local database, so a migration on one ticket
cannot break another. The schema shown is `robodev/database.ts` on this branch. Its migrations
are the branch's schema changes that base does not have yet; each is pending in an environment
until applied there.

- **Database:** schema diagram from `robodev/database.ts`; table browser on this workspace's
  local dev Postgres (`robodev dev`) or read-only on an environment (`db url --read-only`);
  migrations (`migrations status/check/generate`) with the SQL diff.
- **APIs:** endpoints from the API definitions with linked screens and tests, a *Try it*
  panel, recent calls.
- **Environments:** local (one per workspace), a preview per pull request
  (`env preview create --pr`), staging and production: URL, branch, last deploy, deploy log,
  deploy.
- **Logs:** requests (2xx/4xx/5xx), jobs and deploys, with follow; errors link to the screen
  and State that caused them, and to the ticket filed for them.
- **Settings:** secret names (values write-only), sign-in settings, members; *Sign in as* a
  test user through `magic-link`.
- **Backups:** nightly list; a restore always goes into a new project.
- **Ties to the other modes:** States can seed rows into the workspace's local database or
  sign in as a real test user; Share creates the pull request's preview environment, with the
  branch's migrations applied, and Test can run against it; the data model in Build reads this
  branch's `database.ts`; threads that change the schema include the generated migration in
  their commit.
- **Safety:** writes only to local databases and previews; staging and production are
  read-only; production deploys need a confirmation and a project admin; secret values are
  never shown.

## 5. Everything is code in the repo

Whatever a user or an agent does in Studio ends up as files in the app's own repository,
reviewed and shared through git. There is no Studio cloud and no private database. These files
are per branch, like any other file: a State, demo, page or plan made in a workspace exists on
that branch, travels with its pull request and reaches base at Sign off. A teammate who pulls
the branch sees exactly the same project.

| Studio object | Stored as |
|---------------|-----------|
| Style, text and structure edits | Source edits (JSX, Tailwind classes, CSS) |
| Design tokens | The theme file (`src/styles/theme.css` `@theme` / `:root` / `.dark`, or the Tailwind config); Povio UI component settings in its own format |
| States | `.pyro-studio/states/*.state.ts` (typed `defineState({ base, network, storage, env, ui })`) |
| Flows | `.pyro-studio/flows/*.flow.ts` (states + links between elements and states) |
| Demos | `.pyro-studio/demos/*.ts` (steps, focus tags, narration per language, notes, overlay mode) |
| Pages and canvas | `.pyro-studio/pages/*.page.ts` (pages, frames, sizes, the State of each frame) |
| Change plans | `.pyro-studio/plans/`, one file per ticket (planned changes by layer, status, who approved) |
| Product briefs and diagrams | `.pyro-studio/product/` (briefs as markdown, `*.diagram.ts` for flows, sitemap overrides and whiteboards; quick-screen drafts as components under `.pyro-studio/product/drafts/`) |
| Board link | `.pyro-studio/boards.json` |
| Assistant skills | `.pyro-studio/skills/` (variant, state, demo, tokens; teams add their own) |
| E2E test plans | `tests/e2e/<folder>/` (the app's own tests, so outside `.pyro-studio/`) |
| Variants | Child workspaces: branches and worktrees while open; they land in the parent's branch as normal commits |
| Generated outputs | Playwright tests from flows and demos in `.pyro-studio/tests/` (committed); videos and captures in `.pyro-studio/out/` (gitignored or LFS) |

- **One folder only Studio uses.** `.pyro-studio/` sits at the repo root. The app never
  imports it and production builds ignore it; the only Studio changes outside it are the ones
  the user asked for (source edits, theme tokens, E2E tests).
- **Typed files.** A small `@pyro/studio` package (`defineState`, `defineDemo` and so on)
  makes the files diff cleanly, editable by hand and by agents, and checked by `tsc`. Studio
  reads and writes them; nothing is hidden in app data.
- **Headless.** The CLI runs the same files in CI: `pyro studio render-demos`,
  `pyro studio test-flows`.

## 6. Architecture

```
┌──────────── Tool UI (Swift / SwiftUI) ──────────────┐
│ canvas (pan/zoom, frames) │ layers │ style panel ... │
└──────────────┬──────────────────────────────────────┘
               │ UniFFI bindings (commands, events, frame surfaces)
┌──────────────┴─────────── Rust core ────────────────┐
│ Session: pages (pyro-browser), frames (pyro-render) │
│ Inspector: selection, boxes, computed/matched styles│
│ Edit engine: EditIntent → live DOM/CSS patch         │
│ Source bridge: EditIntent → adapter → file edits     │
└──────────────┬──────────────────────────────────────┘
               │ adapters
   React/JSX (oxc or SWC) · Tailwind · plain CSS (lightningcss) · later Vue, Svelte, Astro, HTML
```

### Framework-agnostic core

1. **Element ↔ source mapping.** A build plugin (Vite first, then Next/webpack) stamps
   elements with `data-pyro-src="file:line:col"` (and a stable id). React 19 dropped
   `_debugSource`, so the plugin is required, not optional. Each framework adapter provides
   its own plugin; the core only reads the attribute.
2. **EditIntents** are framework-neutral operations: set style property, add/remove class,
   set text, set attribute, insert/move/wrap/delete element, extract component.
3. **Live first, then source.** An intent is applied to the live page immediately, then the
   adapter writes the source edit in the workspace's worktree; the dev server's HMR reload
   reconciles. A failed or ambiguous source edit reverts the live patch and says why (for
   example, the element comes from a `.map()` loop or a prop).
4. **Framework adapters** own the build plugin, the AST rewrite for their file type, and the
   style strategy (Tailwind: CSS property → utility class, theme tokens first, arbitrary
   values `[..]` as fallback, merge and conflict by tailwind-merge rules; CSS modules and plain
   CSS: edit the matched rule or add a scoped one).

### Shell

Decided 2026-12-11 (Urban); this replaces the earlier Tauri + React shell.

- **Rust core.** One crate (`crates/pyro-studio`) links Pyro and holds everything that is not
  a view: the model and its buttons, the store, and the adapters (git, agent, Boards, backend,
  rendering). It is exposed to Swift through UniFFI: commands as async functions, events as
  callback interfaces.
- **Native macOS shell.** A Swift app with a SwiftUI interface. There is no webview. Pyro's
  frames are drawn natively as Metal layers on the canvas (shared surfaces, no copy through a
  browser).
- **The prototype is the reference.** `apps/studio` (React) stays as the clickable
  specification: its model, stories and tests say what the SwiftUI interface must do. Its
  model functions and tests are ported to the Rust core; its views are rebuilt in SwiftUI.
- **Linux later.** Swift's interface kit is macOS-only, so Linux gets its own shell over the
  same Rust core. Keeping the model and store in Rust is what makes that affordable.

### Engine work needed (shared with any headed Pyro)

- Frame pipeline per canvas frame: incremental `Live` snapshots
  (`crates/pyro-render/src/lib.rs`, `mirror`), damage tracking, frame pacing to the UI instead
  of on-demand screenshots (`engine/screencast.rs` is the starting point).
- GPU raster (the existing `gpu` feature, vello/wgpu) once frames go to a GPU surface.
- Input from the canvas into pages: reuse the `engine/input.rs` and `keyboard.rs` paths.
- Inspector APIs as a Rust surface (not only CDP): matched rules with source locations,
  computed style, box model, hit test at point, element overlays.
- Embedding API: `pyro-browser` as a library outside `pyro serve` (today the `pyro` binary and
  `pyro-cdp` are the only hosts).

### The app

The prototype is one app (`apps/studio`: React, Vite, TypeScript, Tailwind) with one store. Its
structure keeps every mode on the same model (details in `apps/studio/AGENTS.md`). The desktop
app keeps the same layers: model, store and adapters move into the Rust core, and the UI kit,
shell and modes are rebuilt in SwiftUI.

| Layer | Folder | What it holds |
|---|---|---|
| Model | `src/model` | The nouns as types and the buttons as pure, tested functions |
| Simulator | `src/sim` | The demo app as data: screens, test runner, migrations, API answers. A workspace's app is base plus the effects of its commits and unsaved changes, so a renamed button or a new column exists on that branch only, in every mode at once |
| Store | `src/store` | One store over the whole state; its actions are the buttons of section 2 |
| Adapters | `src/adapters` (today the mocks sit with the store) | Git, agent, Boards, backend and rendering, behind interfaces |
| UI kit, shell | `src/ui`, `src/shell` | Studio's own components; router, top bar, workspace switcher, spotlight |
| Modes | `src/modes/*` | home, overview, build, design, test, backend: views over the store |

Dependencies go one way: `model` ← `sim` ← `store` ← `shell` and `modes`. Three rules keep
the modes consistent:

- No mode owns facts (tickets, people, prices, routes, tables) or draws the app by hand: every
  picture of the app is the same frame component, given a spec, a moment and a size.
- Everything is read through one Context: project, workspace, ticket, the app as this
  workspace has it, Now, and whether it is editable. View state (tab, zoom, open panels) stays
  in the mode, keyed by project and workspace.
- Every change goes through one `change` action. It refuses when the workspace is not editable
  and says what to offer instead: start a branch, open locally, or resume.

Today the adapters are mocks in the browser. In the desktop app they are real and live in
the Rust core.

| Adapter | Today (browser prototype) | Desktop app |
|---|---|---|
| Git | Simulated commits, branches and merges | Real git worktrees, one per workspace |
| Agent | Scripted turns that play over time | Claude Code (and Codex) |
| Boards | A mock board | The Povio Boards API |
| Backend | Simulated environments, databases, migrations, logs | The Robodev CLI |
| Rendering | One simulated demo app | Pyro frames of the real app |

## 7. Roles and user stories

Draft, to be confirmed with each role.

- **Product:** sketch quick screens, map flows and the sitemap, write briefs with acceptance
  criteria and hand them to Build; describe a feature and get a working variant to react to;
  review pull requests as before/after frames in every state, with the visual diff, demo video
  and test results attached; turn acceptance criteria into E2E plans and release notes into
  demos.
- **Design:** change spacing, colour and type on the real app across screens and States
  (tokens edit globally, before/after split); unlimited pages and explorations, variants on
  request; save and share for review without git words.
- **Development:** run agent threads in Build (a workspace each, live preview, diffs,
  terminal); select elements and hand the agent its starting files (voice optional); receive
  design work as small source edits and token diffs on the ticket's branch; test every State
  from the OpenAPI contract instead of hand-written mocks.
- **QA:** describe tests in plain words or let AI draft them; scrub runs step by step; fix
  failures in one click (test or app).

The 22 stories are in [`studio/user-stories.md`](studio/user-stories.md): product (P1 to P3),
design (D1 to D4), development (V1 to V3), QA (Q1, Q2), getting started (S1) and working
across branches (W1 to W9). Each names its workspace and ends with what it proves. They run on
the demo project in `apps/studio/src/sim/WORLD.md`.

## 8. Phases

Today the prototype (`apps/studio`) runs every mode on mock adapters in the browser. Each
phase swaps mocks for the real thing or adds a capability. Phases are in order. Phase 2 is the
base for all later ones: agent threads run in a workspace, variants are child workspaces,
States, demos, plans and tests are files on its branch, and Backend shows its database.

| # | Phase | What it is | Done when |
|---|-------|------------|-----------|
| 1 | **Engine spike** | Prove Pyro can drive an interactive canvas, and measure it | A Swift app, with the Rust core bound through UniFFI, opens a Vite React + Tailwind app in 3 Pyro frames, drawn as Metal layers, (phone, tablet, desktop) on a pan/zoom canvas; click selects, an overlay shows the box; pointer and keyboard reach the page; edit → pixels latency and frame cost are measured against the targets below |
| 2 | **Workspaces** | The model on real git: a worktree, dev server and (with Robodev) local database per workspace, the switcher, the buttons of section 2. Includes opening a project from a folder or a GitHub clone | On a real app repo: Start work, and the first edit on base, each create a branch, worktree and dev server; switching keeps unsaved edits and dev servers intact; Save, Share, Sign off, Update from main, Pull, Park, Resume, Open locally and Discard do what section 2 says against GitHub; a conflict is listed in plain words; every mode reads the current workspace and the address names it |
| 3 | **Inspector** | See what an element is and where it comes from | Layers tree; computed and matched styles with source file:line; box model; spacing guides; select ↔ open in editor (VS Code URL); drag to select several elements |
| 4 | **Assistant and AI variants** | Claude Code and Codex inside Studio, able to do what the user can | Cmd K with Claude Code or Codex on the user's own account; an action bus shared by UI and agents (every user action is an agent tool); the selection's source as starting point; voice input; an ask runs in the current workspace or as a variant (a child workspace: worktree + dev server + frame); Keep merges it into the parent |
| 5 | **Live style editing** | Change how things look and see it at once | Style panel and token edits apply live in < 50 ms on all frames; before/after/split for tokens; undo and redo; states (hover, focus, dark mode) forced per frame |
| 6 | **States** | Put the app in any situation; lay screens out by state and size | State panel: network mocks, storage and auth, environment, forced pseudo-states, form pre-fill; base + overrides; copy/paste as JSON; States materialize as forks and open at once in any frame; canvas pages with screens as grids; Interact mode with Reset to state |
| 7 | **Write-back: React + Tailwind** | Visual edits become clean source edits | Style, text, attribute, class and token edits land as minimal, formatted diffs in `.tsx` and the theme file; the HMR round-trip stays in sync; unsafe targets (loops, props, spread) are detected and explained |
| 8 | **Structure edits** | Add and rearrange elements, not only restyle them | Insert from a component palette; move, reorder, wrap, delete; extract component; drag-and-drop on the canvas with flex- and grid-aware drop targets |
| 9 | **Second adapter** | Prove the core is framework-agnostic | Plain HTML/CSS (or Vue) works through the same EditIntent API |
| 10 | **Flows and review** | Link States into flows; give reviewers pictures | Connect States into flows (element → State links); record steps from the canvas; play flows; export as Playwright tests and visual baselines; a visual diff of unsaved edits; Share attaches before/after captures and the visual diff to the pull request |
| 11 | **Overview, Build and Boards** | Tickets, plans and agents in one place, on the real board | Overview of Boards cards with Studio state and Waiting for you; Build work items (cards) with messaging-first Chat, Brief, Plan (change plans, database planning, quick screens), Compare (Now, Planned, Built, drift) and Map; local and Robodev agent threads; cards move with the buttons; Cmd K spotlight in every mode |
| 12 | **Backend** | The Robodev backend of the current workspace | For a Robodev-linked project: the branch's schema and pending migrations, data browser, APIs, environments, logs, settings, backups; a migration applied in one workspace leaves every other database untouched; Share creates the preview with the branch's migrations; staging and production are read-only; a Robodev project can be opened or created from Projects |
| 13 | **Pyro E2E for QA** | Tests in plain words, with runs you can scrub | Plain-word plans (typed or AI-drafted) mapped to Playwright code; a plan library with status; per-step recorded runs with filmstrip scrubbing; replay from snapshots; failure cause and one-click fix (test, app variant, flaky); every run stamped with branch, commit and target |
| 14 | **Demos and videos** | Walkthroughs that stay current | Demo editor (steps over States, profile and screen jumps, element focus tags, per-language narration, internal notes) and library; live playback with optional spotlight; export to `feature-video` `script.json` with Pyro captures; live motion recordings; one-click and CI re-render |
| 15 | **Threads core** | Agent threads as a first-class, event-sourced model in the Rust core, modelled on T3 Code's orchestration (MIT, used as reference, not shipped) | Commands become stored events and a thread projection; a thread has runs, items, queued messages, runtime requests (approvals, questions) and a runtime mode; send, steer, queue, interrupt, resume after restart and roll back to a checkpoint work against a fake provider; a thread binds to a workspace; the action bus is handed to every session as an MCP server |
| 16 | **Providers** | Claude Code, Codex and Antigravity as long-lived sessions | Codex over `codex app-server` JSON-RPC; Claude Code over the CLI's stream-json with control requests (what the Agent SDK wraps), one process per thread instead of per turn; Antigravity over ACP (`agy`); each passes the same contract suite on a recorded fake: start, resume, model and effort, permission prompts answered from Studio, interrupt, subagents, MCP servers; one opt-in live check per provider |
| 17 | **Threads on the Mac** | Native screens replace the assistant panel and Build's agent lane | Thread list per workspace, chat with streaming and tool items, approval prompts, model/effort/mode pickers, queue and interrupt, turn diff, pull request and CI status; "Waiting for you" lists pending requests; Build's Brief, Plan and Compare sit on a thread |
| 18 | **Remote access** | The core reachable from another device | A WebSocket interface on the core with snapshot + event streams resumable by sequence; pairing by QR code into scoped, renewable sessions; reachable on LAN and Tailscale; an optional tunnel for outside access; a small hosted push service (APNs, FCM) that carries no content |
| 19 | **Phone app** | iPhone and Android, React Native | One app for both: pair, thread list, chat, approvals, review captures, Boards cards; push for "Waiting for you"; a live view of a frame as a later step |

Engine spike targets:

| Measure | Target |
|---------|--------|
| Style edit → pixels, 3 frames | < 50 ms |
| Hover/click → overlay | < 16 ms |
| Incremental frame at 1280 × 900 | < 8 ms |
| Open a State from a fork | < 300 ms |

## 9. Risks

- **Interactive performance.** Pyro is tuned for throughput and screenshots, not 60 fps
  interaction. The engine spike measures it before anything else is built on the engine.
- **Write-back ambiguity.** Many DOM nodes do not map 1:1 to a JSX site (loops, conditionals,
  component props, CSS-in-JS). Scope v1 to direct JSX + className and be explicit when an edit
  cannot be written.
- **Engine parity gaps** show up as "looks different from Chrome" bug reports; keep a
  one-click "open in Chrome" escape hatch and route gaps into the WPT/reftest work.
- **Dev-server variety.** Start with Vite; Next.js (RSC, server components) is a separate
  adapter.
- **Cost of a workspace.** Each local workspace is a worktree, a dev server and, with Robodev,
  a local database; each variant adds another. A shared package store (bun's cache) keeps disk
  down; Park frees the rest.
- **Simulated against real.** The prototype's git, agents, board and backend are mocks; the
  Workspaces phase tests the model on a real repo before later phases build on it.
- **Merge conflicts,** between tickets and between variants, must stay plain questions about
  one value; where they cannot, an agent proposes and a person confirms.
- **Agents.** Provider terms (third-party products use API keys or the user's own provider
  login under the SDK's rules, not a resold subscription); sandboxing (agents run shell in the
  user's repo: permission modes per thread); cost per thread.

## 10. Decisions

All by Urban, 2026-12-03 unless a date is given.

| Topic | Decision |
|-------|----------|
| Product | An ABE, an Agentic Builder Environment, for teams that build apps with agents; not tied to one app template (2026-12-04). Not a website builder: the app's repo is the source of truth. Framework-agnostic core, React + Tailwind first |
| Storage | Everything is code in the repo. Studio-only files live in `.pyro-studio/`. No Studio cloud, no private database |
| Repo | Same repo: Pyro Studio lives in the Pyro workspace (for example `crates/pyro-studio` for the Rust core, `apps/studio-mac` for the Swift app; `apps/studio` stays as the React prototype), building against Pyro crates directly |
| Users | Designers and developers, equally: states, tokens and demos, and inspector, write-back and agents, are all first-class |
| Agents | 2026-12-11: Studio drives the installed `claude` CLI (and `codex`) and checks that it is installed and has a credential. The supported credential is an Anthropic API key (Claude Console). Studio never shows a claude.ai sign-in of its own: Anthropic does not allow third-party products to offer claude.ai login or subscription rate limits without approval |
| Demo and variants | 2026-12-04: Tours became the top-level **Demo** mode (Overview · Build · Design · Test · Demo · Backend), with files in `.pyro-studio/demos/`. Variants live on the Design canvas: select anything and make a variant, drawn beside the original; there is no separate Variants view |
| Assistant | The assistant can do anything the user can, through one action bus. Variants are an assistant skill, not a screen. Voice input. Undo and redo for every command |
| Modes | Overview · Build · Design · Test, plus Backend for Robodev-linked projects. Product is merged into Build (work items are Povio Boards cards); messaging-first chat; Cmd K spotlight instead of assistant panels. Product diagrams are generated by default, plus freeform. Build is for everyone, terminal and files collapsed by default |
| Boards and projects | Povio Boards is connected by default, with an Overview of every ticket. A projects home; add a project by local folder, GitHub clone or Robodev project |
| Git words | Save is a commit, Share is a pull request. Git words are never the primary label |
| Design surface | Figma-like pages; screens as grids (sizes are columns, states are rows); drag-select; Interact mode and Reset to state. States: overrides, pre-fill, copy/paste, flows. Demos at scale, with an optional overlay. The tokens editor is a tab of the right panel, with before/after |
| QA | Pyro E2E: plain-word plans mapped to Playwright code, with runs you can scrub |
| Video | Both modes: narrated stills with camera moves (`feature-video`) and live motion recordings with a visible pointer (Pyro screencast) |
| Distribution | Desktop app for power users (signed macOS first, then Linux). No cloud version |
| Shell | 2026-12-11: a Rust core exposed through UniFFI to a native Swift macOS app with a SwiftUI interface. No Tauri and no webview; the React prototype is the reference, not the shipped UI. The earlier idea that Pyro later renders Studio's own interface is dropped |
| Plans | Ordered phases, each with a "done when". No time estimates |
| Workspace model (2026-12-04) | One ticket = one branch = one workspace. Scratch workspaces are allowed. Base is read-only. One local database per workspace. Studio has no server of its own. The prototype is one app with one store and one simulated demo app, structured so that the desktop app swaps adapters |
| Threads and T3 Code (2026-12-12) | Studio takes on what T3 Code offers (threads, agent sessions, approvals, pull request and CI status) natively. T3 Code is the reference design, not the base: no Electron fork, no bundled Node server; its server features are rebuilt in the Rust core. Providers: Claude Code, Codex and Antigravity only |
| Phones (2026-12-12) | A phone client for iPhone and Android, in React Native. The thread and approval screens exist twice (SwiftUI on the Mac, React Native on phones); that duplication is accepted |
| Relay (2026-12-13) | Robodev is the relay for everything remote: reaching the Mac from outside its network, and push notifications to phones. No third-party tunnel service. LAN and Tailscale stay as direct paths |

## Companion files

- [`studio/model.md`](studio/model.md): the model, the authority for nouns and button names.
- [`studio/user-stories.md`](studio/user-stories.md): the stories, with a coverage table.
- `apps/studio/`: the app. `AGENTS.md` there explains its structure; `src/sim/WORLD.md`
  defines the demo project.
- `studio/index.html` (presentation) and `studio/plan.html` (plan and architecture as a page,
  with the demo video, captured from the prototype with Pyro and rendered with
  `feature-video`).
- The first prototype, a reference for features and look only (its data is not the demo
  world): `studio/home.html`, `overview.html`, `product.html`, `build.html`, `studio.html`
  (Design, with hash views `#layers`, `#states`, `#variants`, `#demos`), `e2e.html` (Test),
  `backend.html`, and `stories.html` with `videos/`.
