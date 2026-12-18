# Pyro Studio — the model

One page that every mode, every story and every line of code has to agree with.
The first prototype had no such page: each mode invented its own world, and nothing followed the
branch you were on. This page comes first from now on.

## The one rule

**Everything you see is "of the current workspace".** The only exceptions are the projects home
and Overview, which look at the whole project.

## The nouns

| Noun | What it is | Where it lives |
|---|---|---|
| **Project** | One app repo opened in Studio | A GitHub repo and a local folder |
| **Workspace** | One branch, checked out in its own worktree, with its own running app and (when Robodev is linked) its own local database | Your machine. The branch itself is on GitHub |
| **Base** | The project's default branch (`main`). A workspace you can look at, click through and test, but not edit | GitHub |
| **Ticket** | A Povio Boards card | Boards |
| **Thread** | A conversation with an agent working in one workspace. Local (Claude Code or Codex on your machine) or cloud (Robodev) | Local threads: your machine. Cloud threads: Boards |
| **Plan** | The change plan for a ticket: what will change, by layer (data, API, routes, flows, screens, tests) | `.pyro-studio/plans/` on the workspace's branch |
| **Screen · state · size** | A route of the app · a named situation it can be in (signed in, no plans, server error) · phone, tablet or desktop | Code, plus `.pyro-studio/states/` on the branch |
| **Change · commit** | One edit by you or an agent · a saved group of edits | The branch |
| **Pull request** | A workspace shared for review | GitHub |
| **Test plan · test run** | Steps in plain words mapped to Playwright code · one execution against one branch at one commit | `tests/e2e/` on the branch · runs are local or from CI |
| **Environment** | A running copy of the backend: local (one per workspace), preview (one per pull request), staging, production | Robodev |
| **Variant** | A child workspace for trying an alternative of anything on the canvas, drawn beside the original | A branch off the parent's branch |
| **Demo** | A walkthrough of the app: steps over screens, states and sizes, with narration and notes; played live or exported as a narrated video | `.pyro-studio/demos/` on the branch |

## Workspaces

- **A ticket has at most one workspace.** Starting work on a ticket (planning it, building it, or
  handing it to an agent) creates the branch and the workspace and records the branch on the
  card. The card moves to Planning while there is only a plan, and to In Progress when building
  starts. The plan is a file on that branch, so planning is already work on a branch.
- **Branch names say what they are.** `studio/acme-151-bulk-invites` for a ticket,
  `studio/pricing-polish` for work without a ticket, `robodev/acme-163` for a cloud agent,
  `variant/dense-cards` for a variant.
- **Work without a ticket is allowed.** It gets a scratch workspace. You can attach it to a ticket
  or create a ticket from it later.
- **Base is read-only.** The first edit on `main` asks "Start a branch for this change?" and
  carries the edit over. One click, no lost work.
- **Three ways a workspace runs:**
  - *Local*: a worktree and a dev server on your machine. Full editing.
  - *Preview*: someone else's branch, as GitHub has it. You see it without checking anything
    out: its deployed preview once it has a pull request, sample data before that. "Open
    locally" gives you a worktree when you want to edit.
  - *Cloud*: a Robodev agent's branch. You see its plan, messages, pull request and preview.
- **Switching is instant and safe.** Each workspace is its own worktree, so nothing is stashed:
  unsaved edits stay where they are, agents keep running, dev servers keep serving. The switcher
  shows each workspace's ticket, branch, unsaved count, agent status and pull request.
- **The top bar always says where you are:** ticket key, branch, unsaved changes, and how far the
  branch is ahead of or behind base.

## What the buttons mean

| Button | Git | Also |
|---|---|---|
| **Start work** (on a ticket) | New branch from base, new worktree, dev server | You choose who does it: you, Claude Code, Codex or the Robodev agent in the cloud. Branch recorded on the card; card to In Progress ("Plan first" keeps it in Planning) |
| **Save** | Commit on this branch (message written for you, editable) and push | The branch is on GitHub from the first Save, so it is backed up and teammates can open it |
| **Share** | Open a pull request to base, with before/after captures | Asks to save first when there are unsaved changes. Robodev creates the preview environment; card to Review |
| **Approve · Request changes** | A review on a teammate's pull request | Shown when your review is requested. The owner signs off |
| **Sign off** | Approve and squash-merge the pull request into base | Workspace removed (worktree, dev server, local database); card to Done; warns about pending checks, failing tests and planned items that were not built |
| **Send back** | Nothing merged | The agent or owner gets your note; card back to In Progress |
| **Keep** (a variant) | Squash-merge the variant into its parent's branch | The variant's workspace is removed |
| **Park** | Branch kept | Asks to save or discard unsaved changes, stops the agent, frees the worktree, dev server and local database. Resume brings them back |
| **Update from main** | Replay this branch on top of base's new commits | Shown when base has moved. A conflict is listed in plain words ("Both changed the Pro card padding: main has 16, yours 12") with Keep mine / Take main's |
| **Pull** | Fetch a teammate's commits on this branch | Shown when someone else pushed to it |
| **Open locally** | Check out a teammate's or a cloud agent's branch in a worktree | You get your own running app and local database for it |
| **Discard** | Throw away unsaved changes, or delete the branch | Asks first |

Two kinds of AI help, two rules:

- **An agent working on a ticket** (the chat in Build) commits as it goes: each turn ends in a
  commit on the workspace's branch.
- **The assistant** (Cmd K, from any mode) edits the way you do: its changes are unsaved until
  you press Save.

## Who sees what

Studio has no server of its own. What teammates see comes from what is already shared:

| Shared with the team | Only on your machine |
|---|---|
| Branches, commits, pull requests and checks (GitHub) | Unsaved edits |
| Cards, columns, comments, cloud agent runs (Boards) | Local agent threads and their transcripts |
| Preview, staging and production (Robodev) | Worktrees, dev servers, local databases |
| Everything in `.pyro-studio/` once it is committed | Which workspace you have open, canvas zoom, panel sizes |

So "Waiting for you" is built from: your local threads that need an answer, cloud agent runs
that need a plan approval or an answer, change plans you were asked to approve, pull requests
where your review is requested, your tickets that are ready to sign off, your branches that
conflict with main, and errors nobody is assigned to. For a teammate's ticket you see the branch, commits, pull
request and preview, never their local chat.

## What each mode shows

| Mode | Scope | Shows |
|---|---|---|
| **Projects** | Everything | Your projects; add by folder, GitHub clone or Robodev project |
| **Overview** | Whole project | Every ticket with its Studio state (plan, agent, branch, pull request, tests, design), across all branches. Opening a ticket switches to its workspace |
| **Build** | Workspace | The ticket's brief, the plan, the chat with the agent, changes, and Now · Planned · Built |
| **Design** | Workspace | This branch's screens as a canvas (sizes as columns, states as rows), layers, inspector and tokens. Select anything to make a variant of it: the variant is drawn beside the original, from its own branch, with Keep, Park, Discard and Open. Save commits here |
| **Test** | Workspace | This branch's test plans, and runs stamped with branch, commit and target |
| **Demo** | Workspace | This branch's demos: walkthroughs played live or exported as a narrated video. They are files on the branch, so a demo changes with the feature it shows |
| **Backend** | Workspace | This branch's schema and pending migrations; its local database; its preview. Staging and production are the same from every workspace and read-only |

**Now · Planned · Built** has one meaning everywhere:
*Now* is base at the point this branch last met it. *Planned* is Now with the plan applied.
*Built* is this workspace. *Drift* is where Planned and Built differ.

**Backend follows the workspace too.** Each workspace has its own local database, so a migration
on one ticket cannot break another. The schema you see is `robodev/database.ts` on this branch.
Its migrations are this branch's schema changes that base does not have yet, and each
environment says whether they are applied there: local when you apply them, the preview when the
pull request is opened, staging and production when the work is merged and deployed.
A preview starts with the tables and the sign-in users but no app rows; "Load sample data" fills it.

**Tests live on the branch.** Tests drafted for a ticket travel with its pull request. A run is
always "these tests, on this branch at this commit, against this target", and says so.

## Addresses

Every screen has an address that names the project and the workspace, so a link always opens the
same thing and switching mode can never lose the branch:

- `#/` projects
- `#/p/<project>/overview`
- `#/p/<project>/w/<workspace>/build | design | test | demo | backend`, where `<workspace>` is `main`,
  a ticket key (`acme-151`) or the name of a branch without a ticket (`brand-refresh`). A ticket
  whose work has not started opens on `main` with the ticket in focus; the same address keeps
  working once it has a branch.

## How the prototype is built

One app (`apps/studio`: React, Vite, TypeScript, Tailwind), one store, one definition of the demo
app that every mode draws from:

- **Model** (`src/model`): the nouns above as types, and the buttons above as functions.
- **Simulator** (`src/sim`): the demo app as data. A workspace's app is base plus the effects of
  its commits and unsaved changes, so a renamed button, a new column or a new screen exists on
  that branch only, in every mode at once. The same simulator draws the canvas, the previews,
  the comparisons and the test filmstrips, runs the tests, answers API calls, runs migrations and
  writes the files and diffs.
- **Store** (`src/store`): one document holding every project. Its actions are the buttons
  above. It also plays the mock agents and teammates.
- **Shell** (`src/shell`): the address, the top bar with the workspace switcher, Cmd K, and the
  Save, Share and Sign off dialogs that every mode shares.
- **Modes** (`src/modes`): views over the store. No mode keeps its own copy of tickets, people,
  prices, routes or tables.

Today git, the agents, Boards, the backend and rendering are simulated in the browser. The
desktop app replaces them with real git worktrees, Claude Code, the Boards API, the Robodev CLI
and Pyro frames behind the same store actions, without changing the modes.
