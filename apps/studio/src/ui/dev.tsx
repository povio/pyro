/*
  The kit gallery (dev/kit.html): every component in every variant and state, plus two compositions
  built only from kit parts. All names and numbers here are sample content for looking at the kit.
*/
import { StrictMode, useEffect, useState, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import {
  ArrowUp,
  AtSign,
  Bell,
  Bot,
  ChevronDown,
  ChevronRight,
  ChevronsUpDown,
  Columns3,
  Component,
  Copy,
  Database,
  Download,
  Ellipsis,
  ExternalLink,
  Eye,
  FileCode,
  FlaskConical,
  Folder,
  Frame,
  GitBranch,
  GitPullRequest,
  Hammer,
  Hand,
  Inbox,
  LayoutGrid,
  MessageSquare,
  Monitor,
  Moon,
  MousePointer2,
  Palette,
  Paperclip,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Rows3,
  Save,
  Search,
  Settings,
  Share2,
  Smartphone,
  Sun,
  Tablet,
  Trash2,
  Type,
  Undo2,
  Redo2,
} from 'lucide-react';
import '../index.css';
import {
  Avatar,
  AvatarStack,
  Badge,
  Banner,
  Button,
  Card,
  Checkbox,
  CodeBlock,
  ColorField,
  Combobox,
  ContextMenu,
  Dialog,
  DiffView,
  Divider,
  Drawer,
  EmptyState,
  Field,
  IconButton,
  Input,
  Kbd,
  KeyValue,
  Link,
  ListRow,
  Logo,
  Menu,
  NumberField,
  Panel,
  PanelHeader,
  Pill,
  Popover,
  Progress,
  ScrollArea,
  SearchInput,
  SectionTitle,
  Segmented,
  Select,
  Skeleton,
  Slider,
  Spinner,
  SplitPane,
  Stat,
  StatusDot,
  Steps,
  Switch,
  Table,
  Tabs,
  Tag,
  Textarea,
  Toaster,
  Toolbar,
  ToolbarSpacer,
  Tooltip,
  Tree,
  cn,
  confirm,
  toast,
  useHotkey,
  type DiffFile,
  type MenuItem,
  type Step,
  type Tone,
  type TreeNode,
} from './index';

/* ───────────────────────── sample content ───────────────────────── */

const PEOPLE = [
  { name: 'Urban L.', color: '#2f6bff' },
  { name: 'Ana Lopez', color: '#7c3aed' },
  { name: 'Maya Kovac', color: '#d9480f' },
  { name: 'Jon Rus', color: '#0f8a4f' },
  { name: 'Robodev', color: '#5f6571' },
];

const WORK = [
  { key: 'ACME-151', title: 'Invite several teammates at once', state: 'Agent working', tone: 'accent' as Tone, pulse: true },
  { key: 'ACME-142', title: 'Annual billing toggle on pricing', state: 'Ready to sign off', tone: 'ok' as Tone },
  { key: 'ACME-155', title: 'Upgrade test fails after button rename', state: 'Needs your answer', tone: 'warn' as Tone },
  { key: 'ACME-163', title: 'Usage page with seat and storage meters', state: 'Shared for review', tone: 'blue' as Tone },
  { key: 'ACME-166', title: 'Checkout shows a spinner while the card is checked', state: 'Not started', tone: 'neutral' as Tone },
  { key: 'ACME-169', title: 'Server error on plans in the preview', state: 'Checks failed', tone: 'bad' as Tone },
];

const STEPS: Step[] = [
  { label: 'Read the brief and the plan', status: 'done', meta: '2 files' },
  { label: 'Add a multi-email field to the invite dialog', status: 'done', detail: 'InviteDialog.tsx, EmailChips.tsx' },
  { label: 'Send one invite per address', status: 'done', detail: 'POST /api/invites accepts a list' },
  { label: 'Run the team settings tests', status: 'running' },
  { label: 'Update the empty state copy', status: 'todo' },
  { label: 'Migrate old pending invites', status: 'skipped', detail: 'Not in the plan' },
];

const DIFF: DiffFile[] = [
  {
    file: 'apps/fe/src/routes/settings/team/InviteDialog.tsx',
    added: 6,
    removed: 2,
    hunks: [
      {
        line: 18,
        del: ['  const [email, setEmail] = useState("");', '  const canSend = isEmail(email);'],
        add: ['  const [emails, setEmails] = useState<string[]>([]);', '  const canSend = emails.length > 0 && emails.every(isEmail);'],
      },
      { line: 41, del: [], add: ['      <EmailChips value={emails} onChange={setEmails} max={20} />', '      <p className="hint">Paste a list, or press Enter after each address.</p>', '', '      <Button disabled={!canSend}>Send {emails.length} invites</Button>'] },
    ],
  },
  {
    file: 'apps/fe/src/components/EmailChips.tsx',
    added: 3,
    removed: 0,
    isNew: true,
    hunks: [{ line: 1, del: [], add: ['export function EmailChips({ value, onChange, max }: Props) {', '  return <ChipInput value={value} onChange={onChange} max={max} split={/[\\s,;]+/} />;', '}'] }],
  },
  { file: 'apps/fe/src/routes/settings/team/SingleInvite.tsx', added: 0, removed: 1, isDeleted: true, hunks: [{ line: 1, del: ['export { SingleInvite } from "./legacy";'], add: [] }] },
];

const LAYERS: TreeNode[] = [
  {
    id: 'page',
    label: 'TeamPage',
    icon: Frame,
    hint: 'team.tsx:12',
    children: [
      { id: 'nav', label: 'TopNav', icon: Component, hint: 'TopNav.tsx:8' },
      { id: 'h1', label: 'h1', icon: Type, hint: 'team.tsx:21' },
      {
        id: 'list',
        label: 'MemberList',
        icon: Rows3,
        trailing: <Badge tone="warn">varies by state</Badge>,
        children: [
          { id: 'row', label: 'MemberRow', icon: Component, hint: 'MemberRow.tsx:5' },
          { id: 'invite', label: 'Button · Invite', icon: Component, trailing: <Eye className="size-3.5 text-faint" aria-hidden /> },
          { id: 'old', label: 'LegacyBanner', icon: Component, disabled: true },
        ],
      },
    ],
  },
];

const FONTS = [
  { value: 'inter', label: 'Inter' },
  { value: 'geist', label: 'Geist' },
  { value: 'plex', label: 'IBM Plex Sans' },
  { value: 'source', label: 'Source Sans', disabled: true },
  { value: 'mono', label: 'JetBrains Mono', hint: 'mono' },
];

const SCREENS = [
  { value: '/login', label: 'Sign in', hint: '/login' },
  { value: '/pricing', label: 'Pricing', hint: '/pricing' },
  { value: '/checkout', label: 'Checkout', hint: '/checkout' },
  { value: '/checkout/success', label: 'Payment complete', hint: '/checkout/success' },
  { value: '/dashboard', label: 'Dashboard', hint: '/dashboard' },
  { value: '/settings/team', label: 'Team', hint: '/settings/team' },
  { value: '/settings/billing', label: 'Billing', hint: '/settings/billing' },
];

const TONES: Tone[] = ['neutral', 'blue', 'ok', 'warn', 'bad', 'accent', 'violet'];

/* ───────────────────────── gallery scaffolding ───────────────────────── */

function Section({ id, title, note, children }: { id: string; title: string; note?: string; children: ReactNode }) {
  return (
    <section id={id} className="flex flex-col gap-3">
      <div className="flex items-baseline gap-3">
        <h2 className="text-lg font-semibold text-ink">{title}</h2>
        {note && <p className="text-sm text-muted">{note}</p>}
      </div>
      {children}
    </section>
  );
}

function Specimen({ title, children, className, bodyClassName }: { title: string; children: ReactNode; className?: string; bodyClassName?: string }) {
  return (
    <div className={cn('flex min-w-0 flex-col rounded-md border border-line bg-panel', className)}>
      <div className="flex h-8 shrink-0 items-center border-b border-line px-3 font-mono text-xs text-muted">{title}</div>
      <div className={cn('flex flex-1 flex-wrap content-start items-center gap-3 p-3', bodyClassName?.includes('flex-col') && 'flex-nowrap', bodyClassName)}>{children}</div>
    </div>
  );
}

function Grid({ children, cols = 2 }: { children: ReactNode; cols?: 1 | 2 | 3 }) {
  return <div className={cn('grid gap-3', cols === 1 ? 'grid-cols-1' : cols === 2 ? 'grid-cols-2' : 'grid-cols-3')}>{children}</div>;
}

/* ───────────────────────── in context 1: the top bar ───────────────────────── */

function TopBarDemo() {
  const [mode, setMode] = useState('build');
  const [workspace, setWorkspace] = useState('ACME-151');
  const current = WORK.find((w) => w.key === workspace) ?? WORK[0];
  const branch = `studio/${current.key.toLowerCase()}-${current.title.toLowerCase().split(' ').slice(0, 2).join('-')}`;
  return (
    <div className="flex h-11 items-center gap-1.5 border-b border-line bg-panel pl-3 pr-2.5">
      <Logo />
      <Menu
        aria-label="Project"
        trigger={
          <Button variant="ghost" iconRight={ChevronDown} className="font-semibold">
            acme-web
          </Button>
        }
        items={[
          { type: 'section', label: 'Projects' },
          { label: 'acme-web', checked: true },
          { label: 'acme-dashboard', checked: false },
          { type: 'separator' },
          { label: 'All projects', icon: LayoutGrid },
          { label: 'Project settings', icon: Settings },
        ]}
      />
      <Divider vertical className="mx-0.5" />
      <Popover
        aria-label="Workspaces"
        padded={false}
        width={380}
        trigger={
          <Button variant="ghost" aria-label={`Workspace ${current.key}: ${current.title}`} className="min-w-0 shrink gap-2 px-2">
            <span className="shrink-0 font-mono text-xs text-muted">{current.key}</span>
            <span className="min-w-0 truncate">{current.title}</span>
            <Pill icon={GitBranch} mono maxWidth={210} className="bg-panel">
              {branch}
            </Pill>
            <StatusDot tone="warn" className="shrink-0">
              3 unsaved
            </StatusDot>
            <ChevronsUpDown className="size-3.5 shrink-0 text-muted" aria-hidden />
          </Button>
        }
      >
        {({ close }) => (
          <div className="flex flex-col">
            <div className="border-b border-line p-2">
              <SearchInput value="" onValueChange={() => {}} placeholder="Find a workspace or ticket" />
            </div>
            <div className="flex flex-col gap-0.5 p-1">
              {WORK.slice(0, 4).map((w) => (
                <ListRow
                  key={w.key}
                  overline={<span className="font-mono">{w.key}</span>}
                  title={w.title}
                  description={<span className="font-mono text-2xs">studio/{w.key.toLowerCase()}</span>}
                  selected={w.key === workspace}
                  trailing={<StatusDot tone={w.tone} pulse={w.pulse}>{w.state}</StatusDot>}
                  onClick={() => {
                    setWorkspace(w.key);
                    close();
                  }}
                />
              ))}
            </div>
            <div className="flex items-center justify-between border-t border-line bg-panel-2 px-3 py-2 text-xs text-muted">
              <span>main is read-only</span>
              <Link onClick={close}>Open main</Link>
            </div>
          </div>
        )}
      </Popover>
      <ToolbarSpacer />
      <Tabs
        aria-label="Mode"
        variant="pill"
        value={mode}
        onChange={setMode}
        items={[
          { value: 'overview', label: 'Overview' },
          { value: 'build', label: 'Build' },
          { value: 'design', label: 'Design' },
          { value: 'test', label: 'Test' },
          { value: 'backend', label: 'Backend' },
        ]}
      />
      <ToolbarSpacer />
      <Button icon={Search} aria-label="Search" className="w-36 justify-start font-normal text-muted" onClick={() => toast('Search opens with Cmd K')}>
        <span className="flex-1 text-left">Search</span>
        <Kbd keys="mod+k" />
      </Button>
      <Button icon={Save} onClick={() => toast('Saved 3 changes', { tone: 'ok', description: 'studio/acme-151-invite-several' })}>
        Save
      </Button>
      <Button variant="primary" icon={Share2}>
        Share
      </Button>
      <Avatar name="Urban L." color="#2f6bff" className="ml-1" />
    </div>
  );
}

/* ───────────────────────── in context 2: three panes ───────────────────────── */

function WorkspaceDemo() {
  const [selected, setSelected] = useState('ACME-151');
  const [query, setQuery] = useState('');
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState('');
  const [tab, setTab] = useState('design');
  const [left, setLeft] = useState(288);
  const [right, setRight] = useState(296);
  const [w, setW] = useState(395);
  const [h, setH] = useState(263);
  const [gap, setGap] = useState(12);
  const [radius, setRadius] = useState(8);
  const [opacity, setOpacity] = useState(100);
  const [fill, setFill] = useState('#2f6bff');
  const [dir, setDir] = useState('column');
  const [label, setLabel] = useState('Send invites');
  const [font, setFont] = useState('inter');
  const [clip, setClip] = useState(true);
  const rows = WORK.filter((x) => (x.key + ' ' + x.title).toLowerCase().includes(query.toLowerCase()));
  const ticket = WORK.find((x) => x.key === selected) ?? WORK[0];

  return (
    <SplitPane className="h-[640px]" size={left} onResize={setLeft} min={220} max={420} label="Resize work items">
      <Panel title="Work items" meta={`${rows.length}`} actions={<IconButton label="New work item" icon={Plus} size="sm" />}>
        <div className="p-2">
          <SearchInput value={query} onValueChange={setQuery} placeholder="Search tickets" />
        </div>
        <div className="flex flex-col gap-0.5 px-1 pb-2">
          {rows.map((x) => (
            <ListRow
              key={x.key}
              overline={<span className="font-mono">{x.key}</span>}
              title={x.title}
              description={<StatusDot tone={x.tone} pulse={x.pulse} hollow={x.tone === 'neutral'}>{x.state}</StatusDot>}
              selected={x.key === selected}
              onClick={() => setSelected(x.key)}
            />
          ))}
          {rows.length === 0 && <EmptyState compact icon={Inbox} title="No tickets match" text="Try a ticket key or a word from the title." />}
        </div>
      </Panel>
      <SplitPane fixed="second" size={right} onResize={setRight} min={248} max={400} minOther={360} label="Resize properties">
        <div className="flex min-h-0 flex-1 flex-col bg-bg">
          <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line bg-panel px-3">
            <span className="font-mono text-xs text-muted">{ticket.key}</span>
            <span className="min-w-0 truncate text-sm font-semibold">{ticket.title}</span>
            <Badge tone={ticket.tone}>{ticket.state}</Badge>
            <ToolbarSpacer />
            <AvatarStack people={PEOPLE.slice(0, 2)} size="sm" />
            <IconButton label="More" icon={Ellipsis} size="sm" />
          </div>
          <ScrollArea className="flex-1">
            <div className="mx-auto flex max-w-[640px] flex-col gap-4 px-4 py-4">
              <div className="flex flex-col items-end gap-1">
                <div className="max-w-[86%] rounded-md bg-blue-soft px-3 py-2 text-sm text-ink">
                  Let people paste a list of addresses in the invite dialog and send all the invites at once. Keep the limit at 20.
                </div>
                <span className="text-2xs text-faint">You</span>
              </div>
              <div className="flex gap-2.5">
                <Avatar name="Claude Code" color="#d9480f" size="md" />
                <div className="flex min-w-0 flex-1 flex-col gap-2">
                  <div className="text-xs font-medium text-muted">Claude Code</div>
                  <p className="text-sm">
                    Done. The invite dialog now takes several addresses as chips, and one request sends them all. I kept the limit of 20 and
                    show how many are left.
                  </p>
                  <Card padding="none" className="overflow-hidden">
                    <ListRow
                      dense
                      icon={<ChevronRight className={cn('size-3.5 text-muted transition-transform duration-150', open && 'rotate-90')} aria-hidden />}
                      title="Work summary"
                      aria-label="Work summary"
                      trailing={
                        <>
                          <span>3 files</span>
                          <span className="font-mono text-ok-ink">+9</span>
                          <span className="font-mono text-bad-ink">-3</span>
                        </>
                      }
                      onClick={() => setOpen(!open)}
                      className="rounded-none"
                    />
                    {open && (
                      <div className="flex flex-col gap-3 border-t border-line p-3">
                        <Steps steps={STEPS} compact />
                        <DiffView files={DIFF} defaultOpen={1} />
                      </div>
                    )}
                  </Card>
                </div>
              </div>
              <Divider label="Saved to studio/acme-151-invite-several" />
            </div>
          </ScrollArea>
          <div className="shrink-0 px-4 pb-3">
            <div className="mx-auto flex max-w-[640px] flex-col gap-1.5 rounded-md border border-line bg-panel p-2 field-ring">
              <Textarea bare autoGrow minRows={1} maxRows={6} value={draft} onValueChange={setDraft} placeholder="Ask for a change, or type @ to mention a file" aria-label="Message" className="px-1 pt-0.5" />
              <Toolbar>
                <IconButton label="Attach a file" icon={Paperclip} size="sm" />
                <IconButton label="Mention" icon={AtSign} size="sm" />
                <ToolbarSpacer />
                <span className="text-2xs text-faint">Enter to send</span>
                <Button
                  variant="primary"
                  size="sm"
                  icon={ArrowUp}
                  disabled={!draft.trim()}
                  onClick={() => {
                    toast('Message sent', { tone: 'ok' });
                    setDraft('');
                  }}
                >
                  Send
                </Button>
              </Toolbar>
            </div>
          </div>
        </div>
        <Panel
          header={
            <Tabs
              aria-label="Inspector"
              className="h-9 px-3"
              value={tab}
              onChange={setTab}
              items={[
                { value: 'design', label: 'Design' },
                { value: 'tokens', label: 'Tokens' },
                { value: 'code', label: 'Code' },
              ]}
            />
          }
        >
          <div className="flex flex-col gap-3 p-3">
            <div className="flex items-center gap-2">
              <span className="min-w-0 truncate text-sm font-semibold">Button · Invite</span>
              <Tag color="violet">component</Tag>
            </div>
            <Divider />
            <SectionTitle meta="Fill × Hug">Frame</SectionTitle>
            <div className="grid grid-cols-2 gap-2">
              <NumberField label="W" scrub value={w} onChange={setW} min={0} aria-label="Width" />
              <NumberField label="H" scrub value={h} onChange={setH} min={0} aria-label="Height" />
            </div>
            <Divider />
            <SectionTitle>Layout</SectionTitle>
            <Field label="Direction" layout="row">
              <Segmented
                block
                value={dir}
                onChange={setDir}
                options={[
                  { value: 'row', icon: Columns3, ariaLabel: 'Row' },
                  { value: 'column', icon: Rows3, ariaLabel: 'Column' },
                  { value: 'grid', icon: LayoutGrid, ariaLabel: 'Grid' },
                ]}
              />
            </Field>
            <Field label="Gap" layout="row">
              <NumberField value={gap} onChange={setGap} min={0} max={64} unit="px" />
            </Field>
            <Field label="Radius" layout="row">
              <NumberField value={radius} onChange={setRadius} min={0} max={40} unit="px" />
            </Field>
            <Divider />
            <SectionTitle>Appearance</SectionTitle>
            <Field label="Fill" layout="row">
              <ColorField value={fill} onChange={setFill} />
            </Field>
            <Field label="Opacity" layout="row">
              <div className="flex items-center gap-2">
                <Slider value={opacity} onChange={setOpacity} aria-label="Opacity" />
                <span className="w-9 shrink-0 text-right text-xs text-muted tnum">{opacity}%</span>
              </div>
            </Field>
            <Field label="Font" layout="row">
              <Select value={font} onChange={setFont} options={FONTS} />
            </Field>
            <Field label="Label" layout="row">
              <Input value={label} onValueChange={setLabel} />
            </Field>
            <Switch checked={clip} onChange={setClip} label="Clip content" labelFirst />
          </div>
        </Panel>
      </SplitPane>
    </SplitPane>
  );
}

/* ───────────────────────── sections ───────────────────────── */

function Basics() {
  const [busy, setBusy] = useState(false);
  const [bold, setBold] = useState(true);
  const [pct, setPct] = useState(40);
  return (
    <Section id="basics" title="Basics">
      <Grid>
        <Specimen title="Button · variants, md">
          <Button variant="primary">Share</Button>
          <Button>Save</Button>
          <Button variant="ghost">Cancel</Button>
          <Button variant="danger">Discard</Button>
          <Button variant="primary" icon={Play}>Run tests</Button>
          <Button icon={GitPullRequest} iconRight={ChevronDown}>Pull request</Button>
        </Specimen>
        <Specimen title="Button · sm, states">
          <Button size="sm" variant="primary">Sign off</Button>
          <Button size="sm" icon={RefreshCw}>Update from main</Button>
          <Button size="sm" variant="ghost">Park</Button>
          <Button size="sm" variant="danger" icon={Trash2}>Delete</Button>
          <Button disabled>Disabled</Button>
          <Button variant="primary" disabled>Disabled</Button>
          <Button loading={busy} onClick={() => { setBusy(true); window.setTimeout(() => setBusy(false), 1500); }}>
            {busy ? 'Saving' : 'Click to load'}
          </Button>
          <Button variant="primary" loading>Sharing</Button>
          <Button pressed={bold} onClick={() => setBold(!bold)}>Pressed toggle</Button>
        </Specimen>
        <Specimen title="IconButton · label is the tooltip">
          <IconButton label="Undo" icon={Undo2} shortcut="Cmd Z" />
          <IconButton label="Redo" icon={Redo2} shortcut="Shift Cmd Z" />
          <IconButton label="Notifications" icon={Bell} variant="default" />
          <IconButton label="Add" icon={Plus} variant="primary" />
          <IconButton label="Delete" icon={Trash2} variant="danger" />
          <IconButton label="Select tool" icon={MousePointer2} pressed />
          <IconButton label="Hand tool" icon={Hand} />
          <IconButton label="Small" icon={Pencil} size="sm" />
          <IconButton label="Disabled" icon={Download} disabled />
          <IconButton label="Loading" icon={Download} loading />
        </Specimen>
        <Specimen title="Link · Kbd · Spinner">
          <Link href="#basics">Open the plan</Link>
          <Link href="#basics" external>Open in Boards</Link>
          <Link quiet href="#basics">Quiet link</Link>
          <Link onClick={() => toast('A link without href is a button')}>Button link</Link>
          <span className="w-full" />
          <Kbd keys="mod+k" />
          <Kbd keys="shift+mod+z" />
          <Kbd>Esc</Kbd>
          <Kbd keys="enter" />
          <span className="w-full" />
          <Spinner />
          <Spinner size={18} className="text-blue" label="Loading" />
          <span className="inline-flex items-center gap-1.5 text-muted"><Spinner size={12} /> Starting the dev server</span>
        </Specimen>
        <Specimen title="Progress" bodyClassName="flex-col items-stretch">
          <Progress value={pct} label="Running tests" />
          <Progress value={pct} tone="ok" size="md" />
          <Progress value={72} tone="accent" />
          <Progress value={90} tone="warn" />
          <Progress value={100} tone="bad" />
          <div className="flex items-center gap-2">
            <Button size="sm" onClick={() => setPct(Math.max(0, pct - 20))}>Less</Button>
            <Button size="sm" onClick={() => setPct(Math.min(100, pct + 20))}>More</Button>
            <span className="text-xs text-muted tnum">{pct}%</span>
          </div>
        </Specimen>
        <Specimen title="Skeleton" bodyClassName="flex-col items-stretch">
          <div className="flex items-center gap-2.5">
            <Skeleton circle height={24} />
            <div className="flex flex-1 flex-col gap-1.5">
              <Skeleton width="40%" />
              <Skeleton width="70%" height={10} />
            </div>
          </div>
          <Skeleton height={56} className="rounded-md" />
        </Specimen>
      </Grid>
    </Section>
  );
}

function Identity() {
  const [tags, setTags] = useState(['feature', 'billing', 'release 2.4']);
  return (
    <Section id="identity" title="Identity and status">
      <Grid>
        <Specimen title="Logo">
          <Logo size={16} />
          <Logo />
          <Logo size={32} />
          <Logo wordmark />
        </Specimen>
        <Specimen title="Avatar · AvatarStack">
          <Avatar name="Urban L." size="xs" />
          <Avatar name="Ana Lopez" size="sm" />
          <Avatar name="Maya Kovac" />
          <Avatar name="Jon Rus" size="lg" />
          <Avatar name="Robodev" color="#5f6571" />
          <Divider vertical />
          <AvatarStack people={PEOPLE} />
          <AvatarStack people={PEOPLE} size="sm" max={2} />
        </Specimen>
        <Specimen title="Badge · soft">
          {TONES.map((tone) => (
            <Badge key={tone} tone={tone}>{tone}</Badge>
          ))}
          <Badge tone="ok" dot>Ready to sign off</Badge>
          <Badge tone="warn" icon={MessageSquare}>Needs your answer</Badge>
          <Badge tone="blue" icon={GitPullRequest}>#128</Badge>
        </Specimen>
        <Specimen title="Badge · solid">
          {TONES.map((tone) => (
            <Badge key={tone} tone={tone} variant="solid">{tone}</Badge>
          ))}
          <Badge tone="accent" variant="solid">6</Badge>
          <Badge tone="bad" variant="solid">2 failing</Badge>
        </Specimen>
        <Specimen title="StatusDot">
          {TONES.map((tone) => (
            <StatusDot key={tone} tone={tone}>{tone}</StatusDot>
          ))}
          <StatusDot tone="accent" pulse>Agent working</StatusDot>
          <StatusDot hollow>Not started</StatusDot>
          <StatusDot tone="ok" label="Dev server running" />
        </Specimen>
        <Specimen title="Pill · Tag">
          <Pill icon={GitBranch} mono>studio/acme-151-bulk-invites</Pill>
          <Pill icon={GitBranch} mono maxWidth={150}>studio/acme-142-annual-billing-toggle</Pill>
          <Pill icon={GitBranch} mono onClick={() => toast('Branch name copied')} trailing={<Copy className="size-3 text-muted" aria-hidden />}>main</Pill>
          <Pill trailing={<Badge tone="warn">3 unsaved</Badge>}>Local</Pill>
          <Pill icon={<StatusDot tone="ok" />}>localhost:3012</Pill>
          <Divider vertical />
          <Tag>feature</Tag>
          <Tag color="bad">bug</Tag>
          <Tag color="violet">component</Tag>
          <Tag color="#0b7f9c">custom colour</Tag>
          <Tag mono>radius-lg</Tag>
          {tags.map((tag) => (
            <Tag key={tag} onRemove={() => setTags(tags.filter((x) => x !== tag))}>{tag}</Tag>
          ))}
        </Specimen>
      </Grid>
    </Section>
  );
}

function Inputs() {
  const [name, setName] = useState('Bulk invites');
  const [note, setNote] = useState('Grows as you type.\nShift+Enter for a new line.');
  const [n, setN] = useState(12);
  const [pctN, setPctN] = useState(80);
  const [x, setX] = useState(24);
  const [ms, setMs] = useState(0.2);
  const [a, setA] = useState(true);
  const [b, setB] = useState(false);
  const [sw, setSw] = useState(true);
  const [sw2, setSw2] = useState(false);
  const [vol, setVol] = useState(40);
  const [font, setFont] = useState<string | null>('inter');
  const [none, setNone] = useState<string | null>(null);
  const [device, setDevice] = useState('desktop');
  const [screen, setScreen] = useState<string | null>('/pricing');
  const [color, setColor] = useState('#ff5a1f');
  const [color2, setColor2] = useState('#1f9d55');
  const [q, setQ] = useState('');
  const [email, setEmail] = useState('maya@');
  const all = a && b ? true : a || b ? 'mixed' : false;
  return (
    <Section id="inputs" title="Inputs">
      <Grid>
        <Specimen title="Input" bodyClassName="grid grid-cols-2 items-start">
          <Input value={name} onValueChange={setName} aria-label="Name" />
          <Input placeholder="Placeholder" aria-label="Empty" />
          <Input icon={GitBranch} mono defaultValue="studio/pricing-polish" aria-label="Branch" />
          <Input prefix="https://" suffix=".acme.app" defaultValue="preview-128" aria-label="Preview address" />
          <Input invalid defaultValue="not an email" aria-label="Invalid" />
          <Input disabled defaultValue="Disabled" aria-label="Disabled" />
          <Input size="sm" defaultValue="Small" aria-label="Small" />
          <Input size="sm" type="password" defaultValue="secret" aria-label="Password" />
        </Specimen>
        <Specimen title="Textarea · SearchInput" bodyClassName="grid grid-cols-2 items-start">
          <Textarea autoGrow minRows={2} maxRows={6} value={note} onValueChange={setNote} aria-label="Auto-grow note" />
          <Textarea rows={3} placeholder="Fixed three rows" aria-label="Fixed note" />
          <SearchInput value={q} onValueChange={setQ} placeholder="Search tickets" hint={<Kbd keys="mod+k" />} />
          <SearchInput size="sm" value="pricing" onValueChange={() => {}} placeholder="Search" />
        </Specimen>
        <Specimen title="NumberField · arrows, steppers, scrub on the label" bodyClassName="grid grid-cols-3 items-start">
          <NumberField value={n} onChange={setN} aria-label="Plain number" />
          <NumberField value={pctN} onChange={setPctN} min={0} max={100} unit="%" aria-label="Opacity" />
          <NumberField label="X" scrub value={x} onChange={setX} aria-label="X position" />
          <NumberField value={ms} onChange={setMs} step={0.05} min={0} max={2} unit="s" aria-label="Duration" />
          <NumberField size="sm" label="G" scrub value={n} onChange={setN} min={0} aria-label="Gap small" />
          <NumberField value={8} onChange={() => {}} disabled unit="px" aria-label="Disabled number" />
        </Specimen>
        <Specimen title="Checkbox · Switch · Slider" bodyClassName="grid grid-cols-2 items-start">
          <div className="flex flex-col gap-2">
            <Checkbox checked={all} onChange={(v) => { setA(v); setB(v); }} label="All checks" />
            <Checkbox checked={a} onChange={setA} label="Tests pass" className="ml-6" />
            <Checkbox checked={b} onChange={setB} label="Design reviewed" description="Maya approved the styling" className="ml-6" />
            <Checkbox checked disabled onChange={() => {}} label="Disabled, on" />
          </div>
          <div className="flex flex-col gap-2.5">
            <Switch checked={sw} onChange={setSw} label="Show layout grid" />
            <Switch checked={sw2} onChange={setSw2} label="Small switch" size="sm" />
            <Switch checked={false} onChange={() => {}} label="Disabled" disabled />
            <Switch checked={sw} onChange={setSw} label="Label first, pushed apart" labelFirst />
            <div className="flex items-center gap-2">
              <Slider value={vol} onChange={setVol} aria-label="Zoom" />
              <span className="w-8 text-right text-xs text-muted tnum">{vol}</span>
            </div>
            <Slider value={60} onChange={() => {}} disabled aria-label="Disabled slider" />
          </div>
        </Specimen>
        <Specimen title="Select · custom listbox" bodyClassName="grid grid-cols-3 items-start">
          <Select value={font} onChange={setFont} options={FONTS} aria-label="Font" />
          <Select value={none} onChange={setNone} options={FONTS} placeholder="Pick a font" aria-label="Font, empty" />
          <Select
            value={device}
            onChange={setDevice}
            aria-label="Device"
            options={[
              { value: 'phone', label: 'Phone', icon: Smartphone, hint: '390' },
              { value: 'tablet', label: 'Tablet', icon: Tablet, hint: '820' },
              { value: 'desktop', label: 'Desktop', icon: Monitor, hint: '1280' },
            ]}
          />
          <Select size="sm" value={font} onChange={setFont} options={FONTS} aria-label="Font, small" />
          <Select variant="ghost" value={device} onChange={setDevice} aria-label="Device, ghost" options={[{ value: 'phone', label: 'Phone' }, { value: 'tablet', label: 'Tablet' }, { value: 'desktop', label: 'Desktop' }]} />
          <Select value="inter" onChange={() => {}} options={FONTS} disabled aria-label="Font, disabled" />
        </Specimen>
        <Specimen title="Combobox · ColorField" bodyClassName="grid grid-cols-2 items-start">
          <Combobox value={screen} onChange={setScreen} options={SCREENS} placeholder="Find a screen" aria-label="Screen" />
          <Combobox value={null} onChange={() => {}} options={SCREENS} placeholder="Find a screen" icon={Search} aria-label="Screen, empty" />
          <ColorField value={color} onChange={setColor} aria-label="Accent colour" />
          <ColorField value={color2} onChange={setColor2} size="sm" aria-label="Success colour" />
        </Specimen>
        <Specimen title="Field · label, control, hint or error" bodyClassName="grid grid-cols-2 items-start">
          <Field label="Workspace name" hint="Shown in the switcher and on the pull request.">
            <Input value={name} onValueChange={setName} />
          </Field>
          <Field label="Invite by email" error={email.includes('.') ? undefined : 'Enter a full email address.'} required>
            <Input value={email} onValueChange={setEmail} />
          </Field>
          <Field label="Base font" aside="from tokens">
            <Select value={font} onChange={setFont} options={FONTS} />
          </Field>
          <Field label="Notes">
            <Textarea rows={2} placeholder="Optional" />
          </Field>
        </Specimen>
        <Specimen title="Field · row layout (inspector)" bodyClassName="flex-col items-stretch gap-2">
          <Field label="Width" layout="row">
            <NumberField value={x} onChange={setX} unit="px" />
          </Field>
          <Field label="Fill" layout="row">
            <ColorField value={color} onChange={setColor} />
          </Field>
          <Field label="Screen" layout="row" hint="The route this frame shows.">
            <Combobox value={screen} onChange={setScreen} options={SCREENS} />
          </Field>
        </Specimen>
      </Grid>
    </Section>
  );
}

function Navigation() {
  const [tab, setTab] = useState('chat');
  const [mode, setMode] = useState('design');
  const [view, setView] = useState('after');
  const [device, setDevice] = useState('desktop');
  const [align, setAlign] = useState('row');
  const [sort, setSort] = useState('recent');
  const [grid, setGrid] = useState(true);
  const [layer, setLayer] = useState<string | null>('invite');
  const [row, setRow] = useState('b');
  const [last, setLast] = useState('nothing yet');
  const items: MenuItem[] = [
    { type: 'section', label: 'Workspace' },
    { label: 'Rename', icon: Pencil, shortcut: 'mod+r', onSelect: () => setLast('Rename') },
    { label: 'Duplicate as variant', icon: Copy, shortcut: 'mod+d', onSelect: () => setLast('Duplicate as variant') },
    { label: 'Open in Boards', icon: ExternalLink, onSelect: () => setLast('Open in Boards') },
    { label: 'Update from main', icon: RefreshCw, disabled: true, hint: 'up to date' },
    { type: 'separator' },
    { type: 'section', label: 'Sort by' },
    { label: 'Recent', checked: sort === 'recent', keepOpen: true, onSelect: () => setSort('recent') },
    { label: 'Ticket key', checked: sort === 'key', keepOpen: true, onSelect: () => setSort('key') },
    { label: 'Show layout grid', checked: grid, keepOpen: true, onSelect: () => setGrid(!grid) },
    { type: 'separator' },
    { label: 'Discard workspace', icon: Trash2, danger: true, shortcut: 'mod+backspace', onSelect: () => setLast('Discard workspace') },
  ];
  return (
    <Section id="navigation" title="Navigation and grouping">
      <Grid>
        <Specimen title="Tabs · underline" bodyClassName="flex-col items-stretch">
          <Tabs
            aria-label="Ticket sections"
            value={tab}
            onChange={setTab}
            items={[
              { value: 'chat', label: 'Chat', icon: MessageSquare },
              { value: 'brief', label: 'Brief' },
              { value: 'plan', label: 'Plan', trailing: <Badge tone="ok">Approved</Badge> },
              { value: 'changes', label: 'Changes', count: 4 },
              { value: 'compare', label: 'Compare', disabled: true },
            ]}
          />
          <Tabs aria-label="Small tabs" size="sm" stretch value={tab} onChange={setTab} items={[{ value: 'chat', label: 'Chat' }, { value: 'brief', label: 'Brief' }, { value: 'plan', label: 'Plan' }]} />
          <p className="text-xs text-muted">Selected: {tab}. Arrow keys move between tabs.</p>
        </Specimen>
        <Specimen title="Tabs · pill">
          <Tabs
            aria-label="Modes"
            variant="pill"
            value={mode}
            onChange={setMode}
            items={[
              { value: 'overview', label: 'Overview', icon: LayoutGrid },
              { value: 'build', label: 'Build', icon: Hammer },
              { value: 'design', label: 'Design', icon: Palette },
              { value: 'test', label: 'Test', icon: FlaskConical, count: 2 },
              { value: 'backend', label: 'Backend', icon: Database },
            ]}
          />
          <Tabs aria-label="Small pill tabs" variant="pill" size="sm" value={view} onChange={setView} items={[{ value: 'before', label: 'Before' }, { value: 'after', label: 'After' }, { value: 'split', label: 'Split' }]} />
        </Specimen>
        <Specimen title="Segmented">
          <Segmented aria-label="Compare" value={view} onChange={setView} options={[{ value: 'before', label: 'Before' }, { value: 'after', label: 'After' }, { value: 'split', label: 'Split' }]} />
          <Segmented
            aria-label="Device"
            value={device}
            onChange={setDevice}
            options={[
              { value: 'phone', label: 'Phone', icon: Smartphone },
              { value: 'tablet', label: 'Tablet', icon: Tablet },
              { value: 'desktop', label: 'Desktop', icon: Monitor },
            ]}
          />
          <Segmented
            aria-label="Direction"
            value={align}
            onChange={setAlign}
            options={[
              { value: 'row', icon: Columns3, ariaLabel: 'Row' },
              { value: 'column', icon: Rows3, ariaLabel: 'Column' },
              { value: 'grid', icon: LayoutGrid, ariaLabel: 'Grid' },
            ]}
          />
          <Segmented aria-label="Small" size="sm" value={view} onChange={setView} options={[{ value: 'before', label: 'Before' }, { value: 'after', label: 'After' }]} />
          <Segmented aria-label="Disabled" disabled value="a" onChange={() => {}} options={[{ value: 'a', label: 'Now' }, { value: 'b', label: 'Planned' }, { value: 'c', label: 'Built' }]} />
          <Segmented aria-label="Now, planned, built" block value={view} onChange={setView} className="w-full" options={[{ value: 'before', label: 'Now' }, { value: 'after', label: 'Planned' }, { value: 'split', label: 'Built' }, { value: 'drift', label: 'Drift' }, { value: 'all', label: 'All five' }]} />
        </Specimen>
        <Specimen title="Menu · ContextMenu">
          <Menu aria-label="Workspace actions" trigger={<Button iconRight={ChevronDown}>Workspace</Button>} items={items} />
          <Menu aria-label="More actions" placement="bottom-end" trigger={<IconButton label="More actions" icon={Ellipsis} variant="default" />} items={items.slice(1, 4)} />
          <span className="text-xs text-muted">Last picked: {last}</span>
          <ContextMenu aria-label="Frame actions" items={items.slice(1, 4)} className="w-full">
            <div className="flex h-14 items-center justify-center rounded-md border border-dashed border-line-strong text-xs text-muted">Right-click this area</div>
          </ContextMenu>
        </Specimen>
        <Specimen title="Tree · arrows, Right opens, Left closes" bodyClassName="flex-col items-stretch">
          <Tree aria-label="Layers" nodes={LAYERS} selected={layer} onSelect={(id) => setLayer(id)} defaultExpanded={['page', 'list']} />
        </Specimen>
        <Specimen title="ListRow" bodyClassName="flex-col items-stretch gap-0.5">
          <ListRow dense icon={Folder} title="Dense row" trailing="12" onClick={() => setRow('a')} selected={row === 'a'} />
          <ListRow icon={FileCode} title="One line with an icon" trailing={<Kbd>Enter</Kbd>} onClick={() => setRow('b')} selected={row === 'b'} />
          <ListRow
            overline={<span className="font-mono">ACME-142</span>}
            title="Annual billing toggle on pricing"
            description="Ready to sign off · 4 files changed"
            trailing={<Avatar name="Maya Kovac" size="sm" />}
            onClick={() => setRow('c')}
            selected={row === 'c'}
          />
          <ListRow icon={<Avatar name="Robodev" color="#5f6571" size="sm" />} title="Robodev pushed 3 commits" description="2 min ago" />
          <ListRow icon={Bot} title="Disabled row" onClick={() => {}} disabled />
        </Specimen>
      </Grid>
    </Section>
  );
}

function Overlays() {
  const [dialog, setDialog] = useState<null | 'sm' | 'md' | 'lg'>(null);
  const [drawer, setDrawer] = useState(false);
  const [answer, setAnswer] = useState('not asked yet');
  const [message, setMessage] = useState('Add annual billing toggle to pricing');
  const [target, setTarget] = useState('main');
  const [push, setPush] = useState(true);
  return (
    <Section id="overlays" title="Overlays">
      <Grid>
        <Specimen title="Popover · flips and clamps inside the window">
          <Popover aria-label="Share options" width={260} trigger={<Button iconRight={ChevronDown}>Below start</Button>}>
            {({ close }) => (
              <div className="flex flex-col gap-2.5">
                <SectionTitle>Share this workspace</SectionTitle>
                <Field label="Reviewer">
                  <Input placeholder="Name or email" />
                </Field>
                <div className="flex justify-end gap-2">
                  <Button variant="ghost" size="sm" onClick={close}>Cancel</Button>
                  <Button variant="primary" size="sm" onClick={close}>Share</Button>
                </div>
              </div>
            )}
          </Popover>
          <Popover aria-label="Top popover" placement="top" trigger={<Button>Above</Button>}>
            <p className="max-w-48 text-sm">Placed above. With no room above it flips below.</p>
          </Popover>
          <Popover aria-label="Right popover" placement="right-start" trigger={<Button>Right</Button>}>
            <p className="max-w-48 text-sm">Placed to the right of the button.</p>
          </Popover>
          <div className="ml-auto">
            <Popover aria-label="Edge popover" placement="bottom-start" width={320} trigger={<Button>Near the edge</Button>}>
              <p className="text-sm">This panel is 320px wide and starts at the left edge of its button, so it would run off the window. It is pushed back inside.</p>
            </Popover>
          </div>
        </Specimen>
        <Specimen title="Tooltip">
          <Tooltip content="Save your changes to this branch" shortcut="Cmd S">
            <Button icon={Save}>Hover me</Button>
          </Tooltip>
          <Tooltip content="Shown at once" delay={0} placement="right">
            <Button variant="ghost">No delay, right</Button>
          </Tooltip>
          <Tooltip content="Below the pill" placement="bottom">
            <Pill icon={GitBranch} mono>main</Pill>
          </Tooltip>
          <IconButton label="IconButton tooltip" icon={Settings} />
        </Specimen>
        <Specimen title="Dialog · Drawer">
          <Button onClick={() => setDialog('sm')}>Small dialog</Button>
          <Button onClick={() => setDialog('md')}>Save dialog</Button>
          <Button onClick={() => setDialog('lg')}>Large dialog</Button>
          <Button onClick={() => setDrawer(true)}>Open drawer</Button>
        </Specimen>
        <Specimen title="Toasts · confirm()">
          <Button onClick={() => toast('Saved to studio/pricing-polish')}>Plain</Button>
          <Button onClick={() => toast('Shared for review', { tone: 'ok', description: 'Pull request #128 is open.' })}>Success</Button>
          <Button onClick={() => toast('main has 2 new commits', { tone: 'info', action: { label: 'Update', onClick: () => toast('Updated from main', { tone: 'ok' }) } })}>With action</Button>
          <Button onClick={() => toast('Preview is still building', { tone: 'warn' })}>Warning</Button>
          <Button onClick={() => toast('Could not reach Boards', { tone: 'bad', description: 'Check your connection and try again.' })}>Error</Button>
          <Button onClick={() => { const id = toast('Running 12 tests', { tone: 'busy' }); window.setTimeout(() => toast('12 tests passed', { id, tone: 'ok' }), 1600); }}>Busy, then done</Button>
          <span className="w-full" />
          <Button onClick={async () => setAnswer((await confirm({ title: 'Share this workspace?', body: 'This opens a pull request to main with before and after captures.', confirmLabel: 'Share' })) ? 'confirmed' : 'cancelled')}>
            Ask to confirm
          </Button>
          <Button
            variant="danger"
            onClick={async () => setAnswer((await confirm({ title: 'Discard 3 unsaved changes?', body: 'The changes on studio/acme-151 that are not saved will be lost.', confirmLabel: 'Discard changes', tone: 'danger' })) ? 'discarded' : 'kept')}
          >
            Ask before discarding
          </Button>
          <span className="text-xs text-muted">Answer: {answer}</span>
        </Specimen>
      </Grid>

      <Dialog
        open={dialog === 'sm'}
        onClose={() => setDialog(null)}
        size="sm"
        title="Start a branch for this change?"
        description="main is read-only. Your edit is carried over."
        footer={
          <>
            <Button variant="ghost" onClick={() => setDialog(null)}>Not now</Button>
            <Button variant="primary" onClick={() => setDialog(null)}>Start a branch</Button>
          </>
        }
      />
      <Dialog
        open={dialog === 'md'}
        onClose={() => setDialog(null)}
        title="Save changes"
        description="3 changes on studio/pricing-polish"
        footerStart={<Checkbox checked={push} onChange={setPush} label="Also update the pull request" />}
        footer={
          <>
            <Button variant="ghost" onClick={() => setDialog(null)}>Cancel</Button>
            <Button variant="primary" onClick={() => { setDialog(null); toast('Saved 3 changes', { tone: 'ok' }); }}>Save</Button>
          </>
        }
      >
        <div className="flex flex-col gap-3">
          <Field label="Message" hint="Written for you. Edit it if you like.">
            <Input value={message} onValueChange={setMessage} />
          </Field>
          <Field label="Compare with">
            <Select value={target} onChange={setTarget} options={[{ value: 'main', label: 'main' }, { value: 'release', label: 'release/2.4' }, { value: 'variant', label: 'variant/dense-cards' }]} />
          </Field>
          <Banner tone="info">Each save after the first share also updates the pull request.</Banner>
        </div>
      </Dialog>
      <Dialog
        open={dialog === 'lg'}
        onClose={() => setDialog(null)}
        size="lg"
        flush
        title="Changes in this workspace"
        description="A long body scrolls inside the dialog."
        footer={<Button onClick={() => setDialog(null)}>Close</Button>}
      >
        <div className="p-4 pt-1">
          <DiffView files={[...DIFF, ...DIFF.map((f) => ({ ...f, file: f.file.replace('apps/fe', 'apps/admin') }))]} />
        </div>
      </Dialog>
      <Drawer
        open={drawer}
        onClose={() => setDrawer(false)}
        title="Test run"
        description="12 tests on studio/pricing-polish at 3f9c2ab"
        footer={
          <>
            <Button variant="ghost" onClick={() => setDrawer(false)}>Close</Button>
            <Button variant="primary" icon={Play}>Run again</Button>
          </>
        }
      >
        <div className="flex flex-col gap-4">
          <KeyValue items={[{ label: 'Branch', value: 'studio/pricing-polish', mono: true }, { label: 'Target', value: 'Local' }, { label: 'Result', value: <Badge tone="bad">2 failing</Badge> }]} />
          <Steps steps={STEPS} />
        </div>
      </Drawer>
    </Section>
  );
}

interface RunRow {
  id: string;
  name: string;
  branch: string;
  result: 'pass' | 'fail' | 'running';
  time: string;
}

const RUNS: RunRow[] = [
  { id: 'r1', name: 'Pricing shows yearly prices', branch: 'studio/pricing-polish', result: 'pass', time: '1.2 s' },
  { id: 'r2', name: 'Upgrade to Pro from pricing', branch: 'studio/pricing-polish', result: 'fail', time: '4.8 s' },
  { id: 'r3', name: 'Invite several teammates', branch: 'studio/acme-151-bulk-invites', result: 'running', time: '' },
  { id: 'r4', name: 'Sign in with a magic link', branch: 'main', result: 'pass', time: '0.9 s' },
  { id: 'r5', name: 'Checkout declines an expired card', branch: 'main', result: 'pass', time: '2.1 s' },
  { id: 'r6', name: 'Team page lists pending invites', branch: 'studio/acme-151-bulk-invites', result: 'pass', time: '1.7 s' },
  { id: 'r7', name: 'Billing page opens the plan picker', branch: 'main', result: 'pass', time: '1.1 s' },
];

function Layout() {
  const [size, setSize] = useState(180);
  const [vsize, setVsize] = useState(70);
  const [card, setCard] = useState('b');
  const [shown, setShown] = useState(true);
  return (
    <Section id="layout" title="Layout">
      <Grid>
        <Specimen title="Panel · PanelHeader" bodyClassName="items-stretch">
          <Panel
            framed
            className="h-44 flex-1"
            title="Changes"
            icon={GitBranch}
            meta="4 files"
            actions={
              <>
                <IconButton label="Refresh" icon={RefreshCw} size="sm" />
                <IconButton label="Panel menu" icon={Ellipsis} size="sm" />
              </>
            }
            footer={<div className="px-3 py-1.5 text-xs text-muted">Footer slot</div>}
          >
            <div className="flex flex-col gap-0.5 p-1">
              {DIFF.map((f) => (
                <ListRow key={f.file} dense icon={FileCode} title={<span className="font-mono text-xs">{f.file.split('/').pop()}</span>} trailing={<span className="font-mono text-ok-ink">+{f.added}</span>} />
              ))}
            </div>
          </Panel>
          <Panel framed padded className="h-44 flex-1" header={<PanelHeader title="Custom header" actions={<Button size="sm">Action</Button>} />}>
            <p className="text-sm text-muted">A padded body. The body scrolls when the content is taller than the panel.</p>
          </Panel>
        </Specimen>
        <Specimen title="SplitPane · drag the divider, or focus it and use arrows" bodyClassName="flex-col items-stretch">
          <div className="h-44 overflow-hidden rounded-md border border-line">
            <SplitPane className="h-full" size={size} onResize={setSize} min={100} max={320} minOther={120} label="Resize example panes">
              <div className="flex flex-1 items-center justify-center bg-panel-2 text-xs text-muted tnum">{size}px</div>
              <SplitPane direction="vertical" fixed="second" className="h-full" size={vsize} onResize={setVsize} min={40} max={120} minOther={40} label="Resize the bottom pane">
                <div className="flex flex-1 items-center justify-center text-xs text-muted">flexible</div>
                <div className="flex flex-1 items-center justify-center bg-panel-2 text-xs text-muted tnum">{vsize}px</div>
              </SplitPane>
            </SplitPane>
          </div>
        </Specimen>
        <Specimen title="Toolbar · Divider · ScrollArea" bodyClassName="flex-col items-stretch">
          <Toolbar aria-label="Flat toolbar">
            <IconButton label="Undo" icon={Undo2} size="sm" />
            <IconButton label="Redo" icon={Redo2} size="sm" />
            <Divider vertical />
            <Button size="sm" variant="ghost" icon={Plus}>Screen</Button>
            <ToolbarSpacer />
            <Button size="sm">Fit</Button>
          </Toolbar>
          <div className="flex justify-center rounded-md p-3 canvas-dots">
            <Toolbar floating aria-label="Canvas tools">
              <IconButton label="Select" icon={MousePointer2} pressed />
              <IconButton label="Hand" icon={Hand} />
              <IconButton label="Add" icon={Plus} />
              <Divider vertical />
              <IconButton label="Comment" icon={MessageSquare} />
            </Toolbar>
          </div>
          <Divider />
          <Divider label="Opened pull request #128" />
          <ScrollArea className="h-16 rounded-md border border-line p-2 text-xs text-muted">
            {Array.from({ length: 8 }, (_, i) => (
              <div key={i}>Scrolling line {i + 1}</div>
            ))}
          </ScrollArea>
        </Specimen>
        <Specimen title="EmptyState">
          <EmptyState className="flex-1" icon={FlaskConical} title="No tests on this branch yet" text="Describe a flow in plain words and Studio writes the test for it." action={<><Button variant="primary" icon={Plus}>New test</Button><Button variant="ghost">Learn more</Button></>} />
          <EmptyState compact className="flex-1" icon={Inbox} title="Nothing is waiting for you" />
        </Specimen>
        <Specimen title="Banner" bodyClassName="flex-col items-stretch gap-2">
          <Banner tone="info" action={<Button size="sm">Update from main</Button>}>main has 2 new commits.</Banner>
          <Banner tone="ok" title="Ready to sign off.">All checks passed and the plan is built.</Banner>
          <Banner tone="warn" action={<Link>Start a branch</Link>}>main is read-only. Start a branch to edit.</Banner>
          {shown ? (
            <Banner tone="bad" title="2 tests failed." onDismiss={() => setShown(false)} action={<Button size="sm">Open the run</Button>}>
              Upgrade to Pro from pricing, and one more.
            </Banner>
          ) : (
            <Button size="sm" className="self-start" onClick={() => setShown(true)}>Show the dismissed banner</Button>
          )}
        </Specimen>
        <Specimen title="Card · Stat · SectionTitle" bodyClassName="flex-col items-stretch">
          <div className="grid grid-cols-3 gap-2">
            <Card><Stat label="In progress" icon={Play} value="3" hint="2 with an agent" /></Card>
            <Card><Stat label="Tests passing" value="46" delta={{ text: '4', direction: 'up', tone: 'ok' }} hint="of 48" /></Card>
            <Card><Stat label="Failing" value="2" delta={{ text: '1', direction: 'down', tone: 'bad' }} /></Card>
          </div>
          <SectionTitle meta="3" actions={<IconButton label="Add card" icon={Plus} size="sm" />}>Cards</SectionTitle>
          <div className="grid grid-cols-3 gap-2">
            <Card interactive onClick={() => setCard('a')} selected={card === 'a'} aria-label="Interactive card">
              <div className="text-sm font-medium">Interactive</div>
              <div className="text-xs text-muted">Hover, click, Enter</div>
            </Card>
            <Card interactive onClick={() => setCard('b')} selected={card === 'b'} aria-label="Selected card">
              <div className="text-sm font-medium">Selected</div>
              <div className="text-xs text-muted">Blue outline</div>
            </Card>
            <Card raised padding="sm">
              <div className="text-sm font-medium">Raised, small padding</div>
              <div className="text-xs text-muted">For the canvas</div>
            </Card>
          </div>
        </Specimen>
      </Grid>
    </Section>
  );
}

function Data() {
  const [run, setRun] = useState<string | null>('r2');
  return (
    <Section id="data" title="Data">
      <Grid>
        <Specimen title="Table · sticky header, hover, selection" bodyClassName="items-stretch p-0">
          <ScrollArea className="h-44 w-full">
            <Table<RunRow>
              aria-label="Test runs"
              compact
              rows={RUNS}
              rowKey={(r) => r.id}
              selectedKey={run}
              onRowClick={(r) => setRun(r.id)}
              columns={[
                { key: 'name', header: 'Test' },
                { key: 'branch', header: 'Branch', mono: true, muted: true },
                {
                  key: 'result',
                  header: 'Result',
                  width: 96,
                  render: (r) => (r.result === 'running' ? <StatusDot tone="blue" pulse>Running</StatusDot> : <Badge tone={r.result === 'pass' ? 'ok' : 'bad'}>{r.result === 'pass' ? 'Passed' : 'Failed'}</Badge>),
                },
                { key: 'time', header: 'Time', align: 'right', mono: true, width: 72 },
              ]}
            />
          </ScrollArea>
        </Specimen>
        <Specimen title="KeyValue · Steps" bodyClassName="grid grid-cols-2 items-start">
          <div className="flex flex-col gap-4">
            <KeyValue
              items={[
                { label: 'Ticket', value: 'ACME-151', mono: true },
                { label: 'Branch', value: 'studio/acme-151-bulk-invites', mono: true },
                { label: 'Owner', value: <span className="inline-flex items-center gap-1.5"><Avatar name="Urban L." size="xs" /> Urban L.</span> },
                { label: 'Pull request', value: <Link href="#data">#128</Link> },
              ]}
            />
            <KeyValue stacked items={[{ label: 'Stacked label', value: 'Value under the label' }]} />
          </div>
          <Steps steps={STEPS} />
        </Specimen>
        <Specimen title="CodeBlock" bodyClassName="flex-col items-stretch">
          <CodeBlock
            title="tests/e2e/invites.spec.ts"
            lineNumbers
            highlight={[4]}
            code={`test('invite several teammates', async ({ page }) => {\n  await page.goto('/settings/team');\n  await page.getByRole('button', { name: 'Invite' }).click();\n  await page.getByLabel('Emails').fill('ana@acme.dev, jon@acme.dev');\n  await page.getByRole('button', { name: 'Send 2 invites' }).click();\n});`}
          />
          <CodeBlock code={'bun run test --filter invites'} />
        </Specimen>
        <Specimen title="DiffView" bodyClassName="flex-col items-stretch">
          <DiffView files={DIFF} defaultOpen={2} />
        </Specimen>
      </Grid>
    </Section>
  );
}

function Utilities() {
  const [count, setCount] = useState(0);
  const [log, setLog] = useState<string[]>([]);
  const push = (text: string) => setLog((prev) => [text, ...prev].slice(0, 4));
  useHotkey('mod+k', () => {
    setCount((c) => c + 1);
    push('mod+k');
  });
  useHotkey('mod+z', () => push('mod+z'));
  useHotkey('shift+mod+z', () => push('shift+mod+z'));
  useHotkey(['arrowleft', 'arrowright'], (event) => push(event.key));
  return (
    <Section id="utilities" title="Utilities">
      <Grid>
        <Specimen title="useHotkey · mod is Cmd on macOS, Ctrl elsewhere">
          <span className="inline-flex items-center gap-1.5 text-sm">Press <Kbd keys="mod+k" /> <Kbd keys="mod+z" /> <Kbd keys="shift+mod+z" /> or the left and right arrows</span>
          <span className="text-xs text-muted">Cmd K pressed <span data-testid="hotkey-count" className="tnum">{count}</span> times. Last: {log.join(', ') || 'none'}</span>
        </Specimen>
        <Specimen title="Theme tokens" bodyClassName="grid grid-cols-8 gap-2">
          {['bg-bg', 'bg-canvas', 'bg-panel', 'bg-panel-2', 'bg-panel-3', 'bg-field', 'bg-line', 'bg-line-strong', 'bg-ink', 'bg-muted', 'bg-faint', 'bg-accent', 'bg-accent-soft', 'bg-blue', 'bg-blue-soft', 'bg-ok', 'bg-ok-soft', 'bg-warn', 'bg-warn-soft', 'bg-bad', 'bg-bad-soft', 'bg-violet', 'bg-violet-soft', 'bg-diff-add'].map((token) => (
            <div key={token} className="flex flex-col gap-1">
              <div className={cn('h-7 rounded-sm border border-line', token)} />
              <span className="truncate font-mono text-2xs text-muted">{token.slice(3)}</span>
            </div>
          ))}
        </Specimen>
      </Grid>
    </Section>
  );
}

/* ───────────────────────── page ───────────────────────── */

type Theme = 'system' | 'light' | 'dark';

function Gallery() {
  const [theme, setTheme] = useState<Theme>('system');
  useEffect(() => {
    if (theme === 'system') document.documentElement.removeAttribute('data-theme');
    else document.documentElement.setAttribute('data-theme', theme);
  }, [theme]);
  return (
    <div className="h-full overflow-auto scroll-thin" data-gallery="">
      <header className="sticky top-0 z-30 flex h-11 items-center gap-3 border-b border-line bg-panel px-4">
        <Logo wordmark />
        <Tag>UI kit</Tag>
        <nav className="ml-4 flex items-center gap-3 text-xs" aria-label="Sections">
          {['context', 'basics', 'identity', 'inputs', 'navigation', 'overlays', 'layout', 'data', 'utilities'].map((id) => (
            <Link key={id} quiet href={`#${id}`} className="font-normal capitalize text-muted">
              {id}
            </Link>
          ))}
        </nav>
        <ToolbarSpacer />
        <Segmented
          aria-label="Theme"
          size="sm"
          value={theme}
          onChange={setTheme}
          options={[
            { value: 'system', label: 'System', icon: Monitor },
            { value: 'light', label: 'Light', icon: Sun },
            { value: 'dark', label: 'Dark', icon: Moon },
          ]}
        />
      </header>
      <main className="mx-auto flex max-w-[1408px] flex-col gap-10 px-6 pb-24 pt-6">
        <Section id="context" title="In context" note="Two compositions built only from kit parts.">
          <div className="overflow-hidden rounded-md border border-line bg-panel">
            <TopBarDemo />
            <WorkspaceDemo />
          </div>
        </Section>
        <Basics />
        <Identity />
        <Inputs />
        <Navigation />
        <Overlays />
        <Layout />
        <Data />
        <Utilities />
      </main>
      <Toaster />
    </div>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Gallery />
  </StrictMode>,
);
