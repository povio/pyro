# The demo world

The single definition of the demo project "Acme web". Every id, name, price, route, table and
ticket below exists exactly once in code (`src/sim/world/*`) and every mode reads it from the
store. If a mode needs a fact that is not here, it is added here and to `src/sim/world`, never
hard-coded in a mode.

"You" are **Urban L.** (`u-urban`, Developer). The demo is one seat: you see your own local
workspaces and threads, teammates' work only as far as GitHub, Boards and Robodev show it.

## People

| id | name | initials | role | color |
|---|---|---|---|---|
| u-urban | Urban L. | UL | Developer | #2f6bff |
| u-ana | Ana Lopez | AL | Product | #7c3aed |
| u-maya | Maya Kovac | MK | Design | #e8590c |
| u-jon | Jon Rus | JR | QA | #14803d |

## Board (Povio Boards, key ACME, "Acme web")

Columns: `c-todo` To Do (todo, #8b93a1) · `c-planning` Planning (todo, #7c3aed) · `c-progress`
In Progress (in_progress, #2f6bff) · `c-review` Review (in_progress, #e8590c) · `c-done` Done
(done, #14803d).
Milestones: `m-24` Release 2.4 (phase "Q1 growth") · `m-25` Release 2.5 (phase "Q1 growth").

## The app on `main`

Project: id `acme-web`, repo `povio/acme-web`, folder `~/Povio/acme-web`, stack
`React · Vite · Tailwind · Povio UI · Robodev`, base branch `main`, Robodev linked
(project `acme-web`).

### Screens (`routes`)

| route | title | file | auth | nav |
|---|---|---|---|---|
| /login | Sign in | apps/fe/src/routes/login.tsx | public | |
| /pricing | Pricing | apps/fe/src/routes/pricing/index.tsx | public | yes |
| /checkout | Checkout | apps/fe/src/routes/checkout/index.tsx | signed-in | |
| /checkout/success | Payment complete | apps/fe/src/routes/checkout/success.tsx | signed-in | |
| /dashboard | Dashboard | apps/fe/src/routes/dashboard.tsx | signed-in | yes |
| /settings/team | Team | apps/fe/src/routes/settings/team.tsx | signed-in | yes |
| /settings/billing | Billing | apps/fe/src/routes/settings/billing.tsx | signed-in | yes |

`/usage` (Usage, `apps/fe/src/routes/usage.tsx`, signed-in, nav) exists only where the
`usagePage` feature is on.

Links between screens (the user flow is generated from these): /login → /dashboard ·
/pricing → /checkout (Pro and Team buttons; signed-out visitors go through /login first) ·
/checkout → /checkout/success → /dashboard · /dashboard → /settings/team, /settings/billing,
/pricing · /settings/billing → /pricing ("Change plan").

### Plans and prices (rows of the `plans` table, never hard-coded)

| id | name | price_monthly | price_yearly* | features |
|---|---|---|---|---|
| starter | Starter | 0 | 0 | 3 projects · Community support · 1 GB storage |
| pro | Pro | 29 | 276 | Unlimited projects · Priority support · 100 GB storage |
| team | Team | 59 | 564 | Everything in Pro · SSO and audit log · 1 TB storage |

*`price_yearly` exists only where ACME-142's migration is applied. Yearly shows as the monthly
equivalent: Pro `$23 /mo`, Team `$47 /mo`, with "billed yearly". The saving line (a drift item,
see ACME-142) says "Save $72 a year" for Pro and "Save $144 a year" for Team.

### Features (`features`), all `false` on main

| id | Adds | Ticket | Main files |
|---|---|---|---|
| annualBilling | Monthly/Yearly switch on /pricing (Yearly selected by default), yearly prices, "billed yearly"; /checkout summary and Pay button use the chosen interval, and a /checkout opened directly starts on Yearly too ("Pro plan · yearly", "Pay $276") | ACME-142 | routes/pricing/BillingToggle.tsx (new), routes/pricing/PlanCard.tsx, routes/checkout/OrderSummary.tsx |
| yearlySavingLine | "Save $72 a year" under each paid plan's yearly price | ACME-142 (built, not planned) | routes/pricing/PlanCard.tsx |
| bulkInvites | /settings/team invite form takes several emails (one textarea, comma or new line), a role picker, and "Send N invites" | ACME-151 | routes/settings/InviteForm.tsx |
| pendingInvites | "Pending invites" list on /settings/team with Resend and Revoke; invites sent from the form show there ("invited just now") until the screen is left | ACME-151 | routes/settings/PendingInvites.tsx (new) |
| onboardingChecklist | "Get started" checklist card on /dashboard: 4 steps with progress, saved per team | ACME-160 | routes/dashboard/OnboardingChecklist.tsx (new) |
| usagePage | /usage with seats, storage and API-call meters against plan limits; nav item | ACME-163 | routes/usage.tsx (new) |
| checkoutSpinner | Pay shows a spinner and is disabled while the card is checked | ACME-166 | routes/checkout/PayButton.tsx |
| denseCards | Tighter plan cards: less padding, smaller feature text, 2 columns on phone | ACME-149 | routes/pricing/PlanCard.tsx |

All files above are under `apps/fe/src/`.

Each feature also names the screens it shows on (`screens` in `FEATURES`): annualBilling /pricing and
/checkout · yearlySavingLine /pricing · bulkInvites and pendingInvites /settings/team ·
onboardingChecklist /dashboard · usagePage /usage · checkoutSpinner /checkout · denseCards /pricing.
"Related screens" and "related tests" follow these and the screen each element is drawn on, never
the folder a file is in: `InviteForm.tsx` sits next to `billing.tsx` and is on the team screen only.

### Contract nodes (`nodes`), values on main

Stories, tests and the assistant refer to these ids. The simulator may define more nodes; it
may not rename these. `file` is under `apps/fe/src/`.

| id | kind | props on main | file |
|---|---|---|---|
| pricing.title | text | text "Simple pricing for every team" | routes/pricing/index.tsx |
| pricing.subtitle | text | text "Start free. Upgrade when your team grows." | routes/pricing/index.tsx |
| pricing.grid | grid | gap 24 | routes/pricing/index.tsx |
| pricing.card.starter | card | padding 24 | routes/pricing/PlanCard.tsx |
| pricing.card.pro | card | padding 24, highlighted true | routes/pricing/PlanCard.tsx |
| pricing.card.team | card | padding 24 | routes/pricing/PlanCard.tsx |
| pricing.card.pro.badge | badge | text "Most popular", hidden false | routes/pricing/PlanCard.tsx |
| pricing.card.starter.cta | button | text "Start free", variant "outline" | routes/pricing/PlanCard.tsx |
| pricing.card.pro.cta | button | text "Upgrade to Pro", variant "primary" | routes/pricing/PlanCard.tsx |
| pricing.card.team.cta | button | text "Talk to sales", variant "outline" | routes/pricing/PlanCard.tsx |
| checkout.title | text | text "Checkout" | routes/checkout/index.tsx |
| checkout.pay | button | text "Pay", variant "primary" (the amount is appended: "Pay $29") | routes/checkout/PayButton.tsx |
| team.title | text | text "Team" | routes/settings/team.tsx |
| team.invite.submit | button | text "Send invite", variant "outline" | routes/settings/InviteForm.tsx |
| dashboard.title | text | text "Welcome back" | routes/dashboard.tsx |
| login.submit | button | text "Sign in", variant "primary" | routes/login.tsx |

No card has a `radius` on main: a card's corners are the theme's `--radius-lg`, so changing that token
rounds every card. `radius` stays an editable field of every card (empty means "from the theme"); a
branch that sets it gives that one card its own corners. Buttons and inputs follow `--radius-md` the same way.

The root commit has `pricing.card.pro.cta.text = "Upgrade"`; commit `a1b2c3d` on main renames it
(see History). That rename is why the Upgrade test fails on main.

### Tokens (apps/fe/src/styles/theme.css), values on main

`--color-primary` #2f6bff · `--color-primary-foreground` #ffffff · `--color-background` #ffffff ·
`--color-surface` #f6f7f9 · `--color-foreground` #16181d · `--color-muted` #646a75 ·
`--color-border` #dfe2e7 · `--color-success` #14803d · `--color-danger` #d8432f ·
`--radius-sm` 6px · `--radius-md` 10px · `--radius-lg` 14px · `--font-sans` Inter ·
`--text-base` 15px · `--spacing` 4px · `--shadow-card` 0 1px 2px rgb(0 0 0 / 0.06) ·
`--size-control` 40px.
Groups for the editor: Colors, Typography, Spacing, Radius, Sizing, Effects.
Each of `--radius-lg`, `--color-primary`, `--text-base` and `--size-control` visibly restyles every
screen: cards, buttons and icons, the whole type scale with its line heights, and the height of
buttons, inputs and the navigation.

### Tables (robodev/database.ts) on main

- **users**: id uuid pk · email text unique · name text · created_at timestamp
- **teams**: id uuid pk · name text · plan_id text → plans.id · seats_limit integer default 5 · created_at timestamp
- **team_members**: id uuid pk · team_id uuid → teams.id (cascade) · user_id uuid → users.id (cascade) · role text enum admin|member
- **plans**: id text pk · name text · price_monthly integer · features json · sort integer
- **subscriptions**: id uuid pk · team_id uuid → teams.id (cascade) · plan_id text → plans.id · status text enum active|past_due|canceled · current_period_end timestamp
- **invoices**: id uuid pk · subscription_id uuid → subscriptions.id (cascade) · amount integer · status text enum paid|open|refunded · issued_at timestamp

Fixture rows (local databases and staging): users 6 (the four people plus two customers) ·
teams 2 ("Acme", "Globex") · team_members 6 · plans 3 · subscriptions 2 (Acme on pro, active;
Globex on starter) · invoices 4 for Acme ($29 each; three paid, one refunded).
Production has the same tables with larger, read-only sample data (show counts, not all rows).
A **preview** copies tables and sign-in users from staging but **no app rows**: `plans`, `teams`,
`subscriptions`, `invoices` are empty there until someone presses "Load sample data" (the fixture
rows). Of the demo's previews, pr-131 has sample data (Maya loaded it), previews made by a cloud
agent have it (the agent loads it), and pr-128 does not: that is where ACME-169 comes from.

### APIs (apps/robodev-be/src/api)

| id | summary | auth | reads | writes | usedBy |
|---|---|---|---|---|---|
| GET /api/plans | List plans with prices | public | plans | | /pricing, /checkout, /settings/billing |
| POST /api/checkout | Start a subscription | user | plans, teams | subscriptions, invoices | /checkout |
| GET /api/me | Signed-in user and team | user | users, teams, team_members | | /dashboard, /settings/team, /settings/billing |
| GET /api/team/members | Team members | user | team_members, users | | /settings/team |
| POST /api/team/invite | Invite one teammate by email | admin | teams | team_members | /settings/team |
| GET /api/billing/invoices | Invoices of the team | user | invoices, subscriptions | | /settings/billing |
| POST /api/auth/sign-in | Sign in with email | public | users | | /login |

`GET /api/plans` has flag `handlesEmpty: false` on main: with no plan rows the handler reads
`plans[0].price_monthly` and throws, which is a 500. That is the error ACME-169 reports from the
pr-128 preview. Setting the flag to `true` makes it return `[]`, and /pricing then shows its
"No plans available" empty state.

### States (.pyro-studio/states) on main

| id | name | color | routes | effect |
|---|---|---|---|---|
| default | Default | #8b93a1 | all | signed out on public screens; signed in as Urban, team Acme on pro, on signed-in screens |
| signed-in | Signed in | #2f6bff | /pricing | vars auth = signed-in: header shows the avatar; Pro card says "Current plan" and its button is disabled |
| no-plans | No plans | #b7791f | /pricing | mock GET /api/plans → empty: "No plans available" empty state with "Contact sales" |
| server-error | Server error | #d8432f | /pricing, /dashboard, /settings/team | mock the screen's main GET → error: "Something went wrong" with "Try again" |
| card-declined | Card declined | #d8432f | /checkout | vars plan = pro, interval = month (a monthly Pro order, $29, on every branch); prefill card 4000 0000 0000 0002; after Pay an alert "Your card was declined" |
| empty-team | Just you | #b7791f | /settings/team | mock GET /api/team/members → only you |

### Canvas pages (.pyro-studio/pages) on main

- `pricing` "Pricing page": /pricing with viewports phone + desktop, states default.
- `upgrade-flow` "Upgrade flow": /pricing → /checkout → /checkout/success, desktop, with links.
- `app` "App": /dashboard, /settings/team, /settings/billing, desktop.

### Variants (on the canvas)

No variant is seeded. A variant is made on Design's canvas from a selection (an element, several picked with
shift, a screen, several screens, a marquee): the canvas context menu, the inspector's "Make a variant" and Cmd K
("Make a variant of the selection: Pro card") open one dialog that asks for a name and, optionally, what to
change. It starts workspace `<slug of the name>` on `variant/<slug>` off the current branch (never inside a
variant), remembers the selection as `Workspace.varies` (`{ routes, nodes, label }`), and when something to
change was said the assistant makes it there, unsaved, by Claude Code ("You, with the assistant"). The words
are the assistant's: on ACME-142 with the Pro card selected, name "Dense cards" and "tighter plan cards" give
`dense-cards` on `variant/dense-cards` with the 5 dense-card changes (`denseCards`, the three paddings 24 → 16,
the grid gap 24 → 16). A variant made from Cmd K's free text ("try a denser variant") has no `varies`; the
canvas draws it beside the screens most of its changes are on.

The parent's canvas draws each live variant beside the frames of the current page whose route it varies: copies
of those frames (same sizes and states) drawn from the variant's app, on a violet ground, labelled "Variant",
its name, branch, "N changes · <who made it>", with Keep · Park · Discard · Open. Several variants of the same
screens line up to the right in the order they were made; other screens of the page make room. Mark changes
(bottom right, kept in the `ui` slice as `design.variants.marks`) outlines the elements a variant changes, or the
whole frame for a theme token. Variant frames cannot be selected or edited there. Keep squash-merges into the
parent ("Keep variant: <name>") and the group goes; Park asks to save first and leaves a chip with Resume and
Discard; Discard asks first. Open switches to the variant's workspace: its own frames are editable there, Save
commits on its branch, and the original (the parent's app, grey ground, "Original") is drawn beside them with
Keep this variant · Discard · Open <parent>. The old address `design/variants` opens the canvas on a page that
has the variants, with them in view.

### Demos (.pyro-studio/demos) on main

- `upgrade-to-pro` "Upgrade to Pro" (folder "Release notes", ready, 5 steps over /pricing →
  /checkout → /checkout/success, each with narration and focus).
- `invite-your-team` "Invite your team" (folder "Onboarding", draft, 3 steps on /settings/team).
- `first-day` "Your first day" (folder "Onboarding", draft, 4 steps: /login → /dashboard).

### Test plans (tests/e2e) on main

Steps are `StepAction`s. `within` names a region (a plan card is a region named after its plan).

1. `upgrade-to-pro` "Upgrade to Pro from pricing" (tests/e2e/upgrade-to-pro.spec.ts)
   1. goto /pricing
   2. expectText "$29" within "Pro"
   3. click button "Upgrade" within "Pro"  ← **fails on main**: the button is named "Upgrade to Pro"
   4. expectUrl /checkout
   5. expectText "Pro plan"
   6. fill "Card number" = "4242 4242 4242 4242"
   7. click button "Pay $29"
   8. expectUrl /checkout/success
2. `pricing-three-plans` "Pricing shows three plans": goto /pricing · expectVisible heading
   "Starter" · heading "Pro" · heading "Team" · expectText "Most popular" within "Pro"
3. `pricing-empty` "Pricing with no plans" : goto /pricing state no-plans · expectText "No plans
   available" · expectVisible link "Contact sales"
4. `sign-in` "Sign in with email": goto /login · fill "Email" · fill "Password" · click button
   "Sign in" · expectUrl /dashboard · expectText "Welcome back"
5. `invite-teammate` "Invite a teammate": goto /settings/team · fill "Email" =
   "new@acme.test" · click button "Send invite" · expectText "Invite sent to new@acme.test"
6. `checkout-declined` "Checkout declines a bad card": goto /checkout state card-declined ·
   click button "Pay $29" · expectVisible alert "Your card was declined" · expectUrl /checkout

On main: 5 pass, 1 fail (`upgrade-to-pro` at step 3).

### History of `main` (oldest first)

| id | author | message | changes |
|---|---|---|---|
| (root) | | the app above, except: Pro button text "Upgrade"; no `no-plans` state, no `pricing-empty` test | |
| 4e1f9a2 | Maya | Empty state when no plans are available (#121) | adds state `no-plans`, test `pricing-empty`; merged from studio/acme-158-empty-plans |
| a1b2c3d | Maya | Clearer CTA on the Pro card | `nodes/pricing.card.pro.cta/text` "Upgrade" → "Upgrade to Pro" |
| 9a37cff | Urban | Bump Povio UI to 6.0 | tokens `--radius-lg` 12px → 14px |

`main` head is `9a37cff`. Staging runs `9a37cff`. Production runs `4e1f9a2` (release v1.8.0).

`main` is checked out on your machine like any workspace, so it has a local environment too:
`local:main` "Local", http://localhost:5173, main's schema, the fixture rows. Tests you run on `main`
and Backend on `main` start on it. CI's run on `main` is CI's, against staging. When work is signed
off into `main`, its migrations are applied to `local:main` with the merge, and CI follows the merge:
it deploys the merge commit to staging (migrations included; activity "Deployed <id> to Staging") and
runs all of main's tests there at the merge commit. That run starts with the sign-off and, at live
speed, finishes a few seconds later, so main's Test shows the new result without a click. Production
stays on `4e1f9a2`.

CI never tests against a database on your machine. On a branch with an open pull request it tests
that pull request's preview, otherwise staging; a cloud agent's runs go the same way. A preview starts
without app rows, so before CI tests one that has none it loads the sample data into it, as a cloud
agent does (activity "Loaded sample data into pr-128 to test it"). Your own runs, and a local agent's,
go against your local database. CI reuses a finished run of exactly what was pushed instead of running
again: one on the pushed commit, or one on unsaved changes that were then saved as that commit.

Commit ids come from what a commit is (parent, message, author, changes; never its time) and from the
order commits are made in, so they are the same on every fresh demo, like main's. The seeded branches:
ACME-142 `277a359` Plan: annual billing · `6a83283` Approve the change plan · `613d4bb` · `14ad925` ·
`4728ba8` Tests for yearly billing; ACME-151 `a6dd922` · `f2409ce` · `18a37fa` · `64fb4e9`; ACME-160
`f652a7d` Plan: onboarding checklist; ACME-163 `232da85` · `2af4600` · `906de0a`; ACME-149 `7ab8c6b`.

### New projects (Add project)

A project added from the projects home is a minimal starter app: one Home screen (`/`), main's
tokens, one test (`home-loads`), no board, and a `users` table plus staging, production and the
local databases only when Robodev is linked. `main` is the repository as it was cloned or opened, at
its own head (one commit, "Initial commit", `9dc2c2e`), and Studio does not change it: Studio's files
are a change like any other, so they go on a branch. Add project leaves a scratch workspace `setup`,
titled "Add Pyro Studio", on `studio/setup` (local: worktree `../<repo>.worktrees/setup`, dev server
on 5174, `local:setup` when Robodev is linked), with one commit, "Add Pyro Studio", saved and pushed:
`.pyro-studio/states/default.ts`, `.pyro-studio/pages/home.json`, `tests/e2e/home-loads.spec.ts`
(and the Pyro plugin in `apps/fe/vite.config.ts`). The project opens on that workspace in Design,
with the toast "Studio's setup is saved on studio/setup, not on main". **Share** opens pull request
#1 "Add Pyro Studio" (a new project's numbers start at 1); **Sign off** squash-merges it into main as
"Add Pyro Studio (#1)", closes the workspace and starts CI's run of main's one test. Until then main
has no states, canvas pages or tests (Design on main says the setup, with the Home page, is on
`studio/setup`, and offers to open it), and its first edit asks "Start a branch for this change?" as
on any base. For Harbor booking (`povio/harbor-booking`) the setup commit is `852f790` and the merge
`8b9976c`.

The seeded projects Acme dashboard (Robodev, added six days ago) and Portfolio site (a folder, twenty
days ago) were set up the same way and signed off when they were added (`starterSignedOff`): main has
"Initial commit" and "Add Pyro Studio (#1)", pull request #1 is merged, CI's run of `home-loads` on
main passed, and they have no open workspace.

The setup the projects home plays is `SETUP_STEPS` in `src/sim/world/starter.ts`, in this order:
Clone or open the project · Detect the stack · Install dependencies · Add .pyro-studio and the Vite
plugin (on `studio/setup`) · Start the app (on main and on `studio/setup`) · Attach Pyro.
Connecting Povio Boards gives the project a board with four starter tickets; with a board picked in
Boards it has that board's key and title, and the tickets are keyed with it (`WEB-1`).

## Tickets and workspaces

Workspace id = ticket key in lower case. Times: spread over the last five days; "today" is the
moment the demo is first opened.

Approving a change plan is a commit of the plan file and a comment "Approved the change plan." by the
approver on the card, so Brief → Comments and the ticket drawer show it. The seeded approvals left one
too: Ana's on ACME-142, yours on ACME-151 and ACME-163.

Pull request numbers the stories name are reserved (`RESERVED_PRS` in `src/sim/world/acme.ts`), so they do
not depend on which agent finishes first: ACME-155 → #132, ACME-163 → #133, ACME-166 → #134. The workspace
of such a ticket carries its number (`reservedPr`) and Share opens the pull request with it. Every other
pull request gets the next free number, starting at #135 (`next.pr`).

### ACME-142 · Annual billing toggle on pricing
feature · high · Review · m-24 · assignee Urban · reporter Ana · design approved
Brief: teams can pay yearly and save 20%; yearly is the default, monthly one click away.
Criteria: (1) Pricing shows a Monthly/Yearly switch with Yearly selected. (2) Yearly shows the
monthly equivalent and "billed yearly". (3) Checkout charges the chosen interval. (4) The
choice is stored on the subscription.
- Workspace `acme-142`, branch `studio/acme-142-annual-billing`, local (yours), forked at `9a37cff`.
- Plan (approved by Ana): data add `plans.price_yearly` integer; data add `subscriptions.interval`
  text enum month|year default month; api change `GET /api/plans` (returns yearly prices);
  api change `POST /api/checkout` (accepts interval); screen change /pricing (`annualBilling`);
  screen change /checkout (order summary shows the interval; part of `annualBilling`);
  test add `yearly-billing`; test add `checkout-yearly`.
- Commits by Claude Code: "Plan: annual billing" (the plan file) · "Yearly prices and billing
  interval" (data + api) · "Billing toggle on pricing, yearly by default" (`annualBilling`,
  `yearlySavingLine`) · "Tests for yearly billing" (adds `yearly-billing`: goto /pricing ·
  expectText "$23" within "Pro" · expectText "billed yearly" within "Pro" · click switch
  "Monthly" · expectText "$29" within "Pro"; and `checkout-yearly`: goto /pricing · click button
  "Upgrade to Pro" within "Pro" · expectUrl /checkout · expectText "Pro plan · yearly" ·
  expectVisible button "Pay $276"). The same commit updates step 7 of `upgrade-to-pro` to click
  "Pay $276", because Yearly is now the default.
- Drift: `yearlySavingLine` is built but not in the plan (1 extra). Nothing missing.
- Thread: Claude Code, status done; last message summarises and says the saving line was added
  beyond the plan.
- PR #128 "Annual billing toggle on pricing", open, pushed. Checks: Build pass · Unit tests pass ·
  E2E fail ("1 of 4 related tests fails: Upgrade to Pro from pricing, also failing on main") ·
  Preview deploy pending → then pass. Review: Ana approved.
- Preview environment `preview:128` "pr-128", https://pr-128.acme-web.robodev.dev, running the
  branch head. Its log has `GET /api/plans 500` entries (preview has no plan rows), linked to
  ACME-169.
- Related tests: `upgrade-to-pro` fail (inherited from main), `pricing-three-plans` pass,
  `yearly-billing` pass, `checkout-yearly` pass → 3 pass, 1 fail.
- Waiting for you: **Sign off the work**.

### ACME-151 · Invite several teammates at once
feature · high · In Progress · m-24 · assignees Urban, Maya · reporter Ana · design requested
Brief: admins paste several emails, pick a role and see pending invites in one place.
Criteria: (1) The invite form accepts several emails separated by commas or new lines.
(2) A role is chosen once for all of them. (3) Pending invites are listed with Resend and Revoke.
(4) Invalid emails are shown before anything is sent.
- Workspace `acme-151`, branch `studio/acme-151-bulk-invites`, local (yours), forked at `9a37cff`.
- Plan (approved): data add table `invites` (id uuid pk, team_id uuid → teams.id cascade, email
  text, role text enum admin|member, status text enum pending|accepted|revoked default pending,
  invited_by uuid → users.id, created_at timestamp); api add `POST /api/team/invites` (bulk);
  api add `GET /api/team/invites`; screen change /settings/team (`bulkInvites`); screen change
  /settings/team (`pendingInvites`); test change `invite-teammate`.
- Commits so far: "Plan: bulk invites" · "invites table and endpoints" (data + api; the agent
  applied this migration to the workspace's local database) · "Invite form takes several emails"
  (`bulkInvites`; button text becomes "Send invites"). All pushed (Save and agent turns push).
- Thread: Claude Code, **working** on the turn "Pending invites list" (steps: read the team
  page · add PendingInvites · wire Resend and Revoke · update the invite test). When it plays to
  the end it commits `pendingInvites` plus the updated `invite-teammate` test and reports done.
  The turn waits until the project is first opened (the Projects home does not count), then plays at
  live speed: "Add PendingInvites" is running when you look, and the turn ends about 45 s after
  opening (15 s, 14 s and 14 s for the three steps left, then the commit and the closing words).
  "Fast" plays it at once; "Paused" holds it.
- No PR yet. No unsaved edits at the start.
- Teammate hook: the demo menu can make Maya push "Tighten the invite form" to this branch
  (`nodes/team.invite/gap` 16 → 12). It then shows as 1 incoming until you Pull.
- Story hooks: follow-up message "make the invite button primary" sets
  `nodes/team.invite.submit/variant` to "primary" (file routes/settings/InviteForm.tsx).
  Backend story: "add a column expires_at timestamp to invites" adds
  `data/tables/invites/columns/expires_at` and a pending migration for this workspace's local
  database.

### ACME-155 · Upgrade test fails after button rename
bug · highest · In Progress · m-24 · assignee Urban · reporter Jon
Brief: E2E "Upgrade to Pro from pricing" fails at step 3: no button named "Upgrade" on the Pro card.
- Workspace `acme-155`, branch `studio/acme-155-upgrade-test`, local (yours), forked at `9a37cff`.
- Thread: Claude Code, status **question**: "The Pro button was renamed from "Upgrade" to
  "Upgrade to Pro" in a1b2c3d (Clearer CTA on the Pro card, Maya). Should I update the test, or
  rename the button back?" Options: `test` "Update the test" (keeps the new name) · `app`
  "Rename the button back".
  - answer `test`: commit `99491d9` "Update Upgrade test for the new button name" changing step 3 of
    `upgrade-to-pro` to click button "Upgrade to Pro" within "Pro" (the step keeps its id, as Test's
    "Update the test" does, so the two make the very same edit); then runs related tests (pass) and
    opens PR #132; status done. Signed off onto `9a37cff`, its merge commit is `3f30ad5`.
  - answer `app`: commit `bf86ace` "Rename the Pro button back to Upgrade" setting
    `nodes/pricing.card.pro.cta/text` to "Upgrade"; then the same.
- No plan (bug). Waiting for you: **Answer the agent**.

### ACME-160 · Onboarding checklist on the dashboard
feature · medium · Planning · m-25 · assignee Ana · reporter Ana
Brief: new teams see 4 steps to get started; progress is saved per team.
Criteria: (1) New teams see a "Get started" card with 4 steps. (2) A step is ticked when it is
done. (3) Progress is saved per team. (4) The card can be dismissed when all steps are done.
- Workspace `acme-160`, branch `studio/acme-160-onboarding-checklist`, pushed by Ana, **not
  checked out by you** (you see it as GitHub has it). One commit "Plan: onboarding checklist".
- Plan (draft, awaiting approval): data add table `onboarding_steps` (id uuid pk, team_id uuid →
  teams.id cascade, step text enum invite|project|billing|profile, done_at timestamp nullable);
  api add `GET /api/onboarding`; api add `POST /api/onboarding/complete`; screen change
  /dashboard (`onboardingChecklist`); test add `onboarding-checklist`.
- No thread yet. No PR. Ana asked you to review the plan.
- Waiting for you: **Approve the change plan**.

### ACME-163 · Usage page with seat and storage meters
feature · medium · In Progress · m-25 · agent Robodev · reporter Ana
Brief: show seats used, storage and API calls against the plan limits.
- Workspace `acme-163`, branch `robodev/acme-163`, **cloud**, forked at `9a37cff`.
- Plan approved (by you, yesterday): route add /usage (`usagePage`); api add `GET /api/usage`;
  data add `teams.storage_used` integer default 0.
- Commits by Robodev agent: "Plan: usage page" · "Usage endpoint and storage counter".
- Thread: Robodev agent, **working** ("Building the usage page"). When it plays to the end:
  commit turning on `usagePage`, opens PR #133 with preview `preview:133`, status done. Like
  ACME-151's turn it waits for the project to be opened, then ends about 75 s later at live speed
  ("Draw the seats, storage and API-call meters" is running when you look); #133's checks finish a
  few seconds after that.

### ACME-149 · Dense plan cards
plan · low · Review · m-25 · assignee Maya · reporter Maya · design requested
Brief: explore a denser card layout for small screens.
- Workspace `acme-149`, branch `studio/acme-149-dense-cards`, Maya's, **not checked out by you**.
- Commits by Maya: "Denser plan cards" (`denseCards` true; `nodes/pricing.card.pro/padding`
  24 → 16, same for starter and team; `nodes/pricing.grid/gap` 24 → 16).
- PR #131 open, preview `preview:131` with sample data. Checks: Build, Unit tests and Preview
  deploy pass; E2E fails on the test that also fails on main (CI's run, against pr-131). Review
  requested from **you**.
- Teammate hook: the demo menu can make Maya sign it off (merge into main).
- Waiting for you: **Review requested by Maya**.
- Touches routes/pricing/PlanCard.tsx, as ACME-142 does: Overview and the switcher show the
  overlap. Their changes do not conflict by themselves. They conflict with a branch that also
  changes the Pro card padding to something else (story D1 sets it to 12 in ACME-142; after
  ACME-149 merges, ACME-142 gets "Both changed the Pro card padding: main has 16, yours 12").

### ACME-158 · Empty state when no plans are available
feature · low · Done · m-24 · assignee Maya. Merged as `4e1f9a2` (#121). Workspace status merged.

### ACME-166 · Checkout shows a spinner while the card is checked
feature · medium · To Do · m-25 · assignee Urban · reporter Jon. Not started.
Criteria: (1) Pay shows a spinner while the card is checked. (2) Pay is disabled meanwhile.
Story hook: "Start Robodev agent" creates workspace `acme-166` on `robodev/acme-166` (cloud).
The agent proposes a plan (screen change /checkout `checkoutSpinner`; test add
`checkout-spinner`), waits for approval, then commits, opens PR #134 with a preview, done.

### ACME-167 · Dark mode for pricing and checkout
feature · low · To Do · m-25 · assignee Maya. Not started.

### ACME-169 · Server error on /api/plans in the preview
error · high · To Do · m-24 · unassigned · reporter Urban (filed from Backend logs).
Brief: GET /api/plans returns 500 on pr-128; the preview has no plan rows.
Waiting for you: **Triage: no assignee**.
Story hook: starting it with Claude Code commits "Return an empty list when there are no plans"
(`api/GET /api/plans/flags/handlesEmpty` → true) and adds test `plans-empty-api`.

## What must be true (checked by unit tests)

- Switching workspace changes what every mode resolves: screens, tests, schema, changes.
- `main`: 6 test plans, 5 pass, `upgrade-to-pro` fails at step 3 with found "Upgrade to Pro".
  The seeded run is CI's against staging; a run you start goes against `local:main`, with the same result.
- `main` has the environments `local:main`, staging and production; `envFor` gives `local:main`.
- `acme-142`: 8 test plans; related (touch /pricing or /checkout): 3 pass, 1 fail.
  Pro shows $23 with Yearly selected and $29 after clicking Monthly.
- `acme-155`: after answering `test`, `upgrade-to-pro` passes there and still fails on main and
  on `acme-142`. After signing off acme-155, main passes it; `acme-142` is 1 behind; after
  "Update from main" `acme-142` passes all 4 related tests.
- `acme-151`: the screens its work touches are exactly `/settings/team` (not `/settings/billing`).
- `acme-151`: schema has `invites`; main's does not; its local database has the table. Adding
  `expires_at` there leaves 1 migration pending on `local:acme-151` only, until it is applied.
- `acme-149` and `acme-142` both touch PlanCard.tsx (overlap), no conflict.
- Two edits that set the same value are not a conflict, at the same path or one inside the other:
  Test's "Update the test" on main (carried to a branch of its own, unsaved) and ACME-155's `test`
  answer, once signed off, leave that branch 1 behind with nothing to choose, and "Update from main"
  takes the edit as applied (0 unsaved).
- A conflict reads "Both changed <the thing>: main has <theirs>, yours <mine>." with short values
  ("the Pro card padding: main has 16, yours 12", "step 3 of Upgrade to Pro from pricing: main has
  "Click Upgrade to Pro on the Pro card", yours …"), and says what each side did for structured
  values ("main changed its status, yours changed its items"). "Waiting for you" lists every branch
  of yours on this machine that conflicts with main, scratch ones too (variants meet their parent).
- After a sign-off into main, CI's run of main's tests is the newest on main, at the merge commit,
  against staging; after ACME-155 (`test`) it passes 6 of 6.
- A run on unsaved changes stays current after a Save of exactly those changes (`savedAs`), and CI
  takes it for the pull request.
- CI's runs are against the open pull request's preview (`preview:128` on ACME-142, `preview:131` on
  ACME-149) or staging, never `local:*`.
- Now · Planned · Built for `acme-142`: every plan item built; drift has 1 extra
  (`yearlySavingLine`), 0 missing.
- With `annualBilling` on, `/checkout` opened directly shows "Pro plan · yearly" and "Pay $276"; on
  main it shows "Pro plan · monthly" and "Pay $29". `checkout-declined` passes on both.
- Editing the items of an approved plan puts it back to `draft` ("Plan changed, needs approval
  again"); ticking a free-text item done does not.
- An edit on `main` is refused with offer `start-branch`; on `acme-160` and `acme-149` with
  `open-locally`; on `acme-163` with `open-locally` (cloud).
- A new project: main is at "Initial commit" with no states, pages or tests, and refuses an edit
  with `start-branch`; `setup` on `studio/setup` is 1 ahead, pushed and editable, with the setup
  commit's three files. Share opens #1, Sign off puts the setup on main as "Add Pyro Studio (#1)"
  and closes the workspace; the seeded Acme dashboard and Portfolio site are in that state.
