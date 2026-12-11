/* Shared mock data for the Pyro Studio prototype.
   Shape follows the real Povio Boards MCP (boards.povio.dev): board → columns (statusGroup) → cards (ticketKey BOARDKEY-N).
   Studio-specific state per card lives in `studio` (not a Boards field). */
window.STUDIO_DATA = {
  board: { id: 'b-acme', key: 'ACME', title: 'Acme web', url: 'https://boards.povio.dev/b/acme', environments: [
    { name: 'Production', branch: 'main' }, { name: 'Staging', branch: 'develop' }, { name: 'pr-128 preview', branch: 'design/pricing-polish' } ] },
  columns: [
    { id: 'c-todo', title: 'To Do', statusGroup: 'todo', color: '#8b93a1' },
    { id: 'c-planning', title: 'Planning', statusGroup: 'todo', color: '#7c3aed' },
    { id: 'c-progress', title: 'In Progress', statusGroup: 'in_progress', color: '#2f6bff' },
    { id: 'c-review', title: 'Review', statusGroup: 'in_progress', color: '#e8590c' },
    { id: 'c-done', title: 'Done', statusGroup: 'done', color: '#14803d' }
  ],
  milestones: [ { id: 'm-24', name: 'Release 2.4', phaseName: 'Q1 growth' }, { id: 'm-25', name: 'Release 2.5', phaseName: 'Q1 growth' } ],
  members: [
    { id: 'u-urban', name: 'Urban L.', initials: 'UL', role: 'Developer', me: true },
    { id: 'u-ana', name: 'Ana Lopez', initials: 'AL', role: 'Product' },
    { id: 'u-maya', name: 'Maya Kovac', initials: 'MK', role: 'Design' },
    { id: 'u-jon', name: 'Jon Rus', initials: 'JR', role: 'QA' }
  ],
  /* stage: idea | planned | building | review | shipped
     studio.plan: 'none' | 'draft' | 'approved'; studio.thread: null | {kind:'local'|'robodev', agent, status:'running'|'needs-input'|'ready'|'merged'|'parked', branch}
     studio.pr: null | {n, checks:'pass'|'pending'|'fail'}; studio.preview: env name | null; studio.e2e: {pass, fail} | null; studio.design: 'none'|'requested'|'approved'
     briefId: links to Product/Build brief ids used in the prototype (b-annual, b-invites, b-onboard) */
  cards: [
    { id: 'k-142', ticketKey: 'ACME-142', title: 'Annual billing toggle on pricing', columnId: 'c-review', priority: 'high', workflowType: 'feature', assignees: ['u-urban'], milestoneId: 'm-24', commentCount: 6, briefId: 'b-annual', stage: 'review',
      descriptionPlain: 'Teams can pay yearly and save 20%. Yearly is the default; monthly stays one click away.',
      studio: { plan: 'approved', thread: { kind: 'local', agent: 'Claude Code', status: 'ready', branch: 'studio/t-annual-billing' }, pr: { n: 128, checks: 'pending' }, preview: 'pr-128 preview', e2e: { pass: 3, fail: 1 }, design: 'approved', waiting: 'Sign off the work' } },
    { id: 'k-151', ticketKey: 'ACME-151', title: 'Invite several teammates at once', columnId: 'c-progress', priority: 'high', workflowType: 'feature', assignees: ['u-urban', 'u-maya'], milestoneId: 'm-24', commentCount: 4, briefId: 'b-invites', stage: 'building',
      descriptionPlain: 'Admins paste several emails, pick a role and see pending invites in one place.',
      studio: { plan: 'approved', thread: { kind: 'local', agent: 'Claude Code', status: 'running', branch: 'studio/t-team-invites' }, pr: null, preview: null, e2e: null, design: 'requested' } },
    { id: 'k-155', ticketKey: 'ACME-155', title: 'Upgrade test fails after button rename', columnId: 'c-progress', priority: 'highest', workflowType: 'bug', assignees: ['u-jon'], milestoneId: 'm-24', commentCount: 2, stage: 'building',
      descriptionPlain: "E2E 'Upgrade to Pro' fails at step 4: no button named Upgrade on the Pro card.",
      studio: { plan: 'none', thread: { kind: 'local', agent: 'Claude Code', status: 'needs-input', branch: 'studio/t-fix-upgrade-test' }, pr: null, preview: null, e2e: { pass: 0, fail: 1 }, design: 'none', waiting: 'Agent asks: update the test or the app?' } },
    { id: 'k-160', ticketKey: 'ACME-160', title: 'Onboarding checklist on the dashboard', columnId: 'c-planning', priority: 'medium', workflowType: 'feature', assignees: ['u-ana'], milestoneId: 'm-25', commentCount: 3, briefId: 'b-onboard', stage: 'planned',
      descriptionPlain: 'New teams see 4 steps to get started; progress is saved per team.',
      studio: { plan: 'draft', thread: null, pr: null, preview: null, e2e: null, design: 'none', waiting: 'Approve the change plan' } },
    { id: 'k-163', ticketKey: 'ACME-163', title: 'Usage page with seat and storage meters', columnId: 'c-progress', priority: 'medium', workflowType: 'feature', assignees: [], agentAssignee: 'Robodev', milestoneId: 'm-25', commentCount: 1, stage: 'building',
      descriptionPlain: 'Show seats used, storage and API calls against the plan limits.',
      studio: { plan: 'approved', thread: { kind: 'robodev', agent: 'Robodev agent', status: 'running', branch: 'robodev/acme-163' }, pr: null, preview: null, e2e: null, design: 'none' } },
    { id: 'k-158', ticketKey: 'ACME-158', title: 'Empty state when no plans are available', columnId: 'c-done', priority: 'low', workflowType: 'feature', assignees: ['u-maya'], milestoneId: 'm-24', commentCount: 2, stage: 'shipped',
      descriptionPlain: 'Friendly empty state with a contact-sales link.',
      studio: { plan: 'approved', thread: { kind: 'local', agent: 'Claude Code', status: 'merged', branch: 'studio/t-empty-plans' }, pr: { n: 121, checks: 'pass' }, preview: null, e2e: { pass: 2, fail: 0 }, design: 'approved' } },
    { id: 'k-166', ticketKey: 'ACME-166', title: 'Checkout shows a spinner while the card is checked', columnId: 'c-todo', priority: 'medium', workflowType: 'feature', assignees: ['u-urban'], milestoneId: 'm-25', commentCount: 1, stage: 'idea',
      descriptionPlain: 'Pay should show a spinner and disable the button while the card is checked.',
      studio: { plan: 'none', thread: null, pr: null, preview: null, e2e: null, design: 'none' } },
    { id: 'k-167', ticketKey: 'ACME-167', title: 'Dark mode for pricing and checkout', columnId: 'c-todo', priority: 'low', workflowType: 'feature', assignees: ['u-maya'], milestoneId: 'm-25', commentCount: 0, stage: 'idea',
      descriptionPlain: 'Use the .dark tokens on pricing and checkout.', studio: { plan: 'none', thread: null, pr: null, preview: null, e2e: null, design: 'none' } },
    { id: 'k-169', ticketKey: 'ACME-169', title: 'Server error on /api/plans in the preview', columnId: 'c-todo', priority: 'high', workflowType: 'error', assignees: [], milestoneId: 'm-24', commentCount: 0, stage: 'idea',
      descriptionPlain: 'GET /api/plans returns 500 on pr-128 (preview has no plan rows). Reported from Backend logs.',
      studio: { plan: 'none', thread: null, pr: null, preview: 'pr-128 preview', e2e: null, design: 'none', waiting: 'Triage: no assignee' } },
    { id: 'k-149', ticketKey: 'ACME-149', title: 'Dense plan cards (variant)', columnId: 'c-review', priority: 'low', workflowType: 'plan', assignees: ['u-maya'], milestoneId: 'm-25', commentCount: 5, stage: 'review',
      descriptionPlain: 'Explore a denser card layout for small screens.',
      studio: { plan: 'approved', thread: { kind: 'local', agent: 'Codex', status: 'parked', branch: 'studio/t-dense-cards' }, pr: null, preview: null, e2e: null, design: 'requested', waiting: 'Design review requested' } }
  ]
};
