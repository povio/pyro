/**
 * Route and component files of the demo app, written from the spec: one JSX element per UI node
 * that lives in the file, plus the lines each switched-on feature adds.
 */
import type { AppSpec, FeatureId, Json, NodeId, NodeProps } from '@/model/types';
import { EXTRA_NODE_FILES } from '@/sim/app/nodes';
import { FE, FEATURES, NODE_FILES } from '@/sim/world/base';

/** The source file of a UI element: the longest node-id prefix in NODE_FILES and EXTRA_NODE_FILES wins. */
export function fileOfNode(id: NodeId): string | undefined {
  let best: string | undefined;
  let len = -1;
  for (const map of [NODE_FILES, EXTRA_NODE_FILES]) {
    for (const [prefix, file] of Object.entries(map)) {
      if (id.startsWith(prefix) && prefix.length >= len) {
        best = file;
        len = prefix.length;
      }
    }
  }
  return best;
}

/** Lines a file has around its elements. JSX lines are indented by the writer. */
interface Block {
  imports?: string[];
  /** Module-level code between the imports and the component. */
  top?: string[];
  /** Inside the component, before `return`. */
  setup?: string[];
  /** JSX before / after the file's elements. */
  before?: string[];
  after?: string[];
  /** JSX placed inside one element, after its own children. */
  inside?: Record<NodeId, string[]>;
}
interface FileMeta extends Block {
  wrap?: [open: string, close: string];
}
interface FeatureBlock extends Block {
  /** The file exists only while the feature is on. */
  isNew?: boolean;
  /** Lines of the file's own `before`/`after` this feature replaces. */
  drops?: string[];
  wrap?: [open: string, close: string];
}

const PLAN_LINE = '<h2 className="font-medium">{plan.name} plan</h2>';
const PRICE_LINE = '<p className="text-muted">${plan.price_monthly} per month</p>';

/** What the files of main contain besides their elements. Keys are under apps/fe/src/. */
const FILE_META: Record<string, FileMeta> = {
  'components/AppShell.tsx': {
    imports: ["import { Outlet } from '@tanstack/react-router';"],
    wrap: ['<div className="min-h-screen bg-background text-foreground">', '</div>'],
    after: ['<Outlet />'],
  },
  'components/ErrorState.tsx': { wrap: ['<div role="alert" className="grid justify-items-center gap-3 py-16">', '</div>'] },
  'routes/login.tsx': {
    imports: ["import { useSignIn } from '@/api/auth';"],
    setup: ['const signIn = useSignIn();'],
    wrap: ['<form className="mx-auto mt-24 flex max-w-sm flex-col gap-4" onSubmit={signIn.submit}>', '</form>'],
  },
  'routes/pricing/index.tsx': {
    imports: ["import { PlanCard } from './PlanCard';"],
    wrap: ['<main className="mx-auto max-w-5xl px-6 py-16 text-center">', '</main>'],
    inside: { 'pricing.grid': ['<PlanCard />'] },
  },
  'routes/pricing/PlanCard.tsx': {
    imports: ["import { usePlans } from '@/api/plans';"],
    setup: ['const { data: plans = [] } = usePlans();'],
  },
  'routes/checkout/index.tsx': {
    imports: ["import { OrderSummary } from './OrderSummary';", "import { PayButton } from './PayButton';"],
    wrap: ['<main className="mx-auto grid max-w-3xl gap-6 px-6 py-12">', '</main>'],
    after: ['<OrderSummary />', '<PayButton />'],
  },
  'routes/checkout/OrderSummary.tsx': {
    imports: ["import { useCheckout } from '@/api/checkout';"],
    setup: ['const { plan } = useCheckout();'],
    inside: { 'checkout.summary': [PLAN_LINE, PRICE_LINE] },
  },
  'routes/checkout/PayButton.tsx': {
    imports: ["import { useCheckout } from '@/api/checkout';"],
    setup: ['const checkout = useCheckout();'],
  },
  'routes/checkout/success.tsx': { wrap: ['<main className="mx-auto max-w-xl px-6 py-24 text-center">', '</main>'] },
  'routes/dashboard.tsx': {
    imports: ["import { useMe } from '@/api/me';"],
    setup: ['const { data: me } = useMe();'],
    wrap: ['<main className="mx-auto grid max-w-5xl gap-6 px-6 py-12">', '</main>'],
  },
  'routes/settings/team.tsx': {
    imports: ["import { useTeamMembers } from '@/api/team';", "import { InviteForm } from './InviteForm';"],
    setup: ['const { data: members = [] } = useTeamMembers();'],
    wrap: ['<main className="mx-auto grid max-w-3xl gap-6 px-6 py-12">', '</main>'],
    inside: { 'team.members': ['<ul>', '  {members.map((member) => (', '    <li key={member.id}>{member.name} · {member.role}</li>', '  ))}', '</ul>'] },
    after: ['<InviteForm />'],
  },
  'routes/settings/InviteForm.tsx': {
    imports: ["import { useInvite } from '@/api/team';"],
    setup: ['const invite = useInvite();'],
    wrap: ['<form onSubmit={invite.submit}>', '</form>'],
  },
  'routes/settings/billing.tsx': {
    imports: ["import { useInvoices } from '@/api/billing';"],
    setup: ['const { data: invoices = [] } = useInvoices();'],
    wrap: ['<main className="mx-auto grid max-w-3xl gap-6 px-6 py-12">', '</main>'],
    inside: { 'billing.invoices': ['<ul>', '  {invoices.map((invoice) => (', '    <li key={invoice.id}>${invoice.amount} · {invoice.status}</li>', '  ))}', '</ul>'] },
  },
};

/** The lines each feature adds while it is on. Keys are under apps/fe/src/. */
export const FEATURE_CODE: Record<FeatureId, Record<string, FeatureBlock>> = {
  annualBilling: {
    'routes/pricing/BillingToggle.tsx': {
      isNew: true,
      imports: ["import { useNavigate, useSearch } from '@tanstack/react-router';"],
      top: [
        "export type Interval = 'month' | 'year';",
        '',
        '/** Yearly is selected unless the address says otherwise. */',
        'export function useBillingInterval(): Interval {',
        "  return useSearch({ strict: false }).interval === 'month' ? 'month' : 'year';",
        '}',
      ],
      setup: ['const interval = useBillingInterval();', 'const navigate = useNavigate();', 'const choose = (interval: Interval) => navigate({ search: { interval } });'],
      after: ['<input type="hidden" name="interval" value={interval} onChange={() => choose(interval)} />'],
    },
    'routes/pricing/PlanCard.tsx': {
      imports: ["import { BillingToggle, useBillingInterval } from './BillingToggle';"],
      top: [
        '/** Yearly is shown as its monthly equivalent, with "billed yearly" under it. */',
        "export function planPrice(plan: { price_monthly: number; price_yearly: number }, interval: 'month' | 'year') {",
        "  return interval === 'year' ? Math.floor(plan.price_yearly / 12) : plan.price_monthly;",
        '}',
      ],
      setup: ['const interval = useBillingInterval();'],
      before: ['<BillingToggle />'],
      after: ["{interval === 'year' && <p className=\"text-sm text-muted\">billed yearly</p>}"],
    },
    'routes/checkout/OrderSummary.tsx': {
      imports: ["import { useBillingInterval } from '../pricing/BillingToggle';"],
      setup: ['const interval = useBillingInterval();'],
      drops: [PLAN_LINE, PRICE_LINE],
      inside: {
        'checkout.summary': ["<h2 className=\"font-medium\">{plan.name} plan · {interval === 'year' ? 'yearly' : 'monthly'}</h2>", "<p className=\"text-muted\">${interval === 'year' ? plan.price_yearly : plan.price_monthly} per {interval}</p>"],
      },
    },
  },
  yearlySavingLine: {
    'routes/pricing/PlanCard.tsx': {
      top: [
        '/** "Save $72 a year": twelve monthly payments minus the yearly price. */',
        'export function YearlySaving({ plan }: { plan: { price_monthly: number; price_yearly: number } }) {',
        '  if (plan.price_monthly === 0) return null;',
        '  return <p className="text-sm text-success">Save ${plan.price_monthly * 12 - plan.price_yearly} a year</p>;',
        '}',
      ],
      after: ["{interval === 'year' && plans.map((plan) => <YearlySaving key={plan.id} plan={plan} />)}"],
    },
  },
  bulkInvites: {
    'routes/settings/InviteForm.tsx': {
      top: [
        '/** Several emails, separated by commas or new lines. */',
        'export function parseEmails(value: string) {',
        '  return value.split(/[\\s,]+/).map((email) => email.trim()).filter(Boolean);',
        '}',
      ],
      after: ['<p className="text-sm text-muted">Invalid emails are listed before anything is sent.</p>'],
    },
  },
  pendingInvites: {
    'routes/settings/PendingInvites.tsx': {
      isNew: true,
      imports: ["import { usePendingInvites, useResendInvite, useRevokeInvite } from '@/api/team';"],
      setup: ['const { data: invites = [] } = usePendingInvites();', 'const resend = useResendInvite();', 'const revoke = useRevokeInvite();'],
      inside: {
        'team.pending': [
          '{invites.map((invite) => (',
          '  <div key={invite.id} className="flex items-center gap-3">',
          '    <span className="flex-1">{invite.email}</span>',
          '    <Button variant="ghost" onClick={() => resend.mutate(invite.id)}>Resend</Button>',
          '    <Button variant="ghost" onClick={() => revoke.mutate(invite.id)}>Revoke</Button>',
          '  </div>',
          '))}',
        ],
      },
    },
    'routes/settings/team.tsx': { imports: ["import { PendingInvites } from './PendingInvites';"], after: ['<PendingInvites />'] },
  },
  onboardingChecklist: {
    'routes/dashboard/OnboardingChecklist.tsx': {
      isNew: true,
      imports: ["import { useOnboarding } from '@/api/onboarding';"],
      top: ["const LABELS = { invite: 'Invite a teammate', project: 'Create a project', billing: 'Add a payment method', profile: 'Complete your profile' };"],
      setup: ['const { data: steps = [] } = useOnboarding();', 'const done = steps.filter((step) => step.done).length;'],
      inside: {
        'dashboard.checklist': [
          '<Progress value={done} max={steps.length} />',
          '{steps.map((step) => (',
          '  <Checkbox key={step.step} checked={step.done} label={LABELS[step.step]} readOnly />',
          '))}',
        ],
      },
    },
    'routes/dashboard.tsx': { imports: ["import { OnboardingChecklist } from './dashboard/OnboardingChecklist';"], after: ['<OnboardingChecklist />'] },
  },
  usagePage: {
    'routes/usage.tsx': {
      isNew: true,
      imports: ["import { useUsage } from '@/api/usage';"],
      setup: ['const { data: usage } = useUsage();'],
      wrap: ['<main className="mx-auto grid max-w-3xl gap-6 px-6 py-12">', '</main>'],
      inside: {
        'usage.meter.seats': ['<Meter label="Seats" value={usage.seats.used} max={usage.seats.limit} />'],
        'usage.meter.storage': ['<Meter label="Storage" value={usage.storage.used} max={usage.storage.limit} unit="GB" />'],
        'usage.meter.apiCalls': ['<Meter label="API calls" value={usage.apiCalls.used} max={usage.apiCalls.limit} />'],
      },
    },
  },
  checkoutSpinner: {
    'routes/checkout/PayButton.tsx': {
      setup: ['const checking = checkout.isPending;'],
      after: ['{checking && <Spinner size="sm" aria-label="Checking the card" />}'],
    },
  },
  denseCards: {
    'routes/pricing/PlanCard.tsx': {
      top: ['/** Tighter cards: smaller feature text, two columns on phones. */', "export const DENSE = 'text-sm leading-5 max-sm:grid-cols-2';"],
    },
  },
};

/**
 * Elements that are in the code only while a feature is on (`show`) or only while it is off (`hide`).
 * Ids the app does not have are ignored.
 */
const FEATURE_NODES: Record<FeatureId, { show?: NodeId[]; hide?: NodeId[] }> = {
  bulkInvites: { show: ['team.invite.emails', 'team.invite.role'], hide: ['team.invite.email'] },
};
function inCode(spec: AppSpec, id: NodeId): boolean {
  let shown: boolean | undefined;
  for (const [feature, nodes] of Object.entries(FEATURE_NODES)) {
    if (nodes.hide?.includes(id) && isOn(spec, feature)) return false;
    if (nodes.show?.includes(id)) shown = shown || isOn(spec, feature);
  }
  return shown !== false;
}

const under = (file: string): string => (file.startsWith(FE) ? file.slice(FE.length) : file);
const isOn = (spec: AppSpec, feature: FeatureId): boolean => spec.features?.[feature] === true;

/** Files a feature touches: the ones the world names plus the ones its lines go into. */
export function featureFiles(feature: FeatureId): string[] {
  const named = (FEATURES as Record<string, { files: readonly string[] }>)[feature]?.files ?? [];
  return [...new Set([...named, ...Object.keys(FEATURE_CODE[feature] ?? {}).map((f) => FE + f)])];
}
/** The feature a file needs to exist, if it is one that a feature creates. */
function creatorOf(file: string): FeatureId | undefined {
  const key = under(file);
  return Object.keys(FEATURE_CODE).find((f) => FEATURE_CODE[f]![key]?.isNew);
}
/**
 * Component and route files the app has whatever the features are: the files with authored
 * content, and the files that hold at least one of the spec's elements.
 */
export function baseSourceFiles(spec: AppSpec): string[] {
  const files = new Set<string>(Object.keys(FILE_META).map((f) => FE + f));
  for (const feature of Object.keys(FEATURE_CODE)) for (const [file, block] of Object.entries(FEATURE_CODE[feature]!)) if (!block.isNew) files.add(FE + file);
  for (const id of Object.keys(spec.nodes ?? {})) {
    const file = fileOfNode(id);
    if (file) files.add(file);
  }
  return [...files].filter((f) => !creatorOf(f));
}
/** Does this route or component file exist in the app as `spec` has it? */
export function sourceFileExists(spec: AppSpec, file: string): boolean {
  if (Object.values(spec.routes ?? {}).some((r) => r?.file === file)) return true;
  const creator = creatorOf(file);
  if (creator) return isOn(spec, creator);
  return baseSourceFiles(spec).includes(file);
}
/** Every route and component file of the app as `spec` has it. */
export function sourceFiles(spec: AppSpec): string[] {
  const files = new Set<string>([...baseSourceFiles(spec), ...Object.values(spec.routes ?? {}).map((r) => r?.file).filter((f): f is string => !!f)]);
  for (const feature of Object.keys(FEATURE_CODE)) if (isOn(spec, feature)) for (const [file, block] of Object.entries(FEATURE_CODE[feature]!)) if (block.isNew) files.add(FE + file);
  return [...files];
}

// ───────────────────────────── elements ─────────────────────────────

const BUTTON = /^(cta|submit|button|btn|action|pay|save|cancel|send|retry|resend|revoke|confirm|continue|upgrade)$/;
const UI_KIT = ['Badge', 'Button', 'Card', 'Checkbox', 'EmptyState', 'Input', 'LinkCard', 'Meter', 'Progress', 'SegmentedControl', 'Select', 'Spinner', 'Switch', 'Textarea'];
const cap = (s: string): string => s.charAt(0).toUpperCase() + s.slice(1);
const size = (prefix: string, n: Json): string => (typeof n === 'number' && n % 4 === 0 ? `${prefix}-${n / 4}` : `${prefix}-[${typeof n === 'number' ? `${n}px` : String(n)}]`);
const px = (prefix: string, n: Json): string => `${prefix}-[${typeof n === 'number' ? `${n}px` : String(n)}]`;

/** A colour that names a theme token is the token's utility: `--color-muted` → `text-muted`. */
const tokenClass = (prefix: string, v: Json): string => (typeof v === 'string' && v.startsWith('--color-') ? `${prefix}-${v.slice('--color-'.length)}` : `${prefix}-[${v}]`);

/** Props that become Tailwind classes. Everything else becomes an attribute, so every prop shows in the code. */
const CLASS_OF: Record<string, (v: Json) => string | undefined> = {
  padding: (v) => size('p', v),
  paddingX: (v) => size('px', v),
  paddingY: (v) => size('py', v),
  margin: (v) => size('m', v),
  gap: (v) => size('gap', v),
  // Only a card with a radius of its own has this class. The others get their corners from <Card> (the theme's --radius-lg).
  radius: (v) => px('rounded', v),
  width: (v) => px('w', v),
  height: (v) => px('h', v),
  fontSize: (v) => px('text', v),
  columns: (v) => `grid-cols-${v}`,
  align: (v) => `text-${v}`,
  weight: (v) => `font-${v}`,
  color: (v) => tokenClass('text', v),
  background: (v) => tokenClass('bg', v),
  highlighted: (v) => (v ? 'ring-2 ring-primary' : undefined),
};
const SKIP = new Set(['text', 'hidden', 'kind']);
/** Elements that are plain HTML landmarks or lists, by the last part of their id. */
const SEMANTIC: Record<string, string> = { header: 'header', nav: 'nav', footer: 'footer', hero: 'section', features: 'ul', list: 'ul' };

function attr(name: string, value: Json): string | undefined {
  if (value === null || value === false) return undefined;
  if (value === true) return name;
  if (typeof value === 'string') return /["{}\\\n]/.test(value) ? `${name}={${JSON.stringify(value)}}` : `${name}="${value}"`;
  return `${name}={${JSON.stringify(value)}}`;
}

function openTag(id: NodeId, props: NodeProps): { tag: string; open: string; text: string } {
  const segs = id.split('.');
  const last = segs[segs.length - 1]!;
  const kind = typeof props.kind === 'string' ? props.kind : '';
  const has = (k: string) => props[k] !== undefined;
  const attrs: string[] = [];
  const cls: string[] = [];
  let tag = 'div';
  const container = has('padding') || has('radius');
  if (kind === 'button' || has('variant') || BUTTON.test(last)) tag = 'Button';
  else if (kind === 'badge' || /^(badge|tag|chip|pill)$/.test(last)) tag = 'Badge';
  else if (kind === 'heading' || /^(title|heading)$/.test(last)) {
    tag = segs.length <= 2 ? 'h1' : 'h2';
    cls.push(segs.length <= 2 ? 'text-3xl font-semibold' : 'text-lg font-medium');
  } else if (kind === 'toggle' || last === 'toggle') tag = 'SegmentedControl';
  else if (SEMANTIC[last]) {
    tag = SEMANTIC[last]!;
    if (has('gap')) cls.push(tag === 'ul' ? 'grid' : 'flex');
  } else if (kind === 'link' || has('href') || segs.includes('link')) tag = 'LinkCard';
  else if (kind === 'card' || segs.includes('card') || container) {
    tag = 'Card';
    if (segs[segs.length - 2] === 'card') attrs.push(`aria-label="${cap(last)}"`);
    if (has('gap')) cls.push('grid');
  } else if (kind === 'grid' || has('gap')) cls.push(/^(row|stack|group|links)$/.test(last) ? 'flex' : 'grid');
  else if (kind === 'select' || (has('label') && /^(role|select)$/.test(last))) tag = 'Select';
  else if (kind === 'input' || has('label') || has('placeholder') || /^(input|field)$/.test(last)) tag = 'Input';
  else if (has('text') || kind === 'text') {
    tag = 'p';
    if (!has('color') && /^(subtitle|description|hint|note|caption)$/.test(last)) cls.push('text-muted');
  }
  for (const [name, value] of Object.entries(props)) {
    if (SKIP.has(name)) continue;
    const toClass = CLASS_OF[name];
    if (toClass) {
      const c = toClass(value);
      if (c) cls.push(c);
    } else {
      const a = attr(name, value);
      if (a) attrs.push(a);
    }
  }
  if (cls.length) attrs.push(`className="${[...new Set(cls)].join(' ')}"`);
  const raw = typeof props.text === 'string' ? props.text : props.text == null ? '' : String(props.text);
  const text = /[{}<>]/.test(raw) ? `{${JSON.stringify(raw)}}` : raw;
  return { tag, open: `<${tag}${attrs.length ? ' ' + attrs.join(' ') : ''}`, text };
}

const groupOf = (id: NodeId): string => id.slice(0, Math.max(0, id.lastIndexOf('.')));
/** Where an element sits among its siblings: 0 first, 9 after everything else. */
function rank(id: NodeId, props: NodeProps): number {
  const last = id.slice(id.lastIndexOf('.') + 1);
  if (/^(badge|tag|chip|pill|eyebrow|header|logo)$/.test(last)) return 0;
  if (/^(title|heading)$/.test(last)) return 1;
  if (/^(subtitle|description|text)$/.test(last)) return 2;
  if (/^(note|secure|footer|hint|caption)$/.test(last)) return 9;
  if (props.variant !== undefined || BUTTON.test(last)) return 8;
  return 5;
}

// ───────────────────────────── files ─────────────────────────────

const pascal = (s: string): string => s.split(/[^a-zA-Z0-9]+/).filter(Boolean).map(cap).join('');
function componentName(file: string, route: boolean): string {
  const parts = file.replace(/\.tsx$/, '').split('/');
  const base = parts[parts.length - 1] === 'index' ? parts[parts.length - 2]! : parts[parts.length - 1]!;
  return (parts.length === 2 && parts[1] === 'index' ? 'Home' : pascal(base)) + (route ? 'Page' : '');
}

export interface SourceFile {
  lines: string[];
  /** 1-based line of each element that is in the file. */
  nodeLine: Record<NodeId, number>;
}

const cache = new WeakMap<AppSpec, Map<string, SourceFile>>();

/** The text of one route or component file. */
export function sourceFile(spec: AppSpec, file: string): SourceFile {
  let perSpec = cache.get(spec);
  if (!perSpec) cache.set(spec, (perSpec = new Map()));
  const hit = perSpec.get(file);
  if (hit) return hit;
  const out = writeSource(spec, file);
  perSpec.set(file, out);
  return out;
}

function writeSource(spec: AppSpec, file: string): SourceFile {
  const key = under(file);
  const meta: FileMeta = FILE_META[key] ?? {};
  const blocks: FeatureBlock[] = Object.keys(FEATURE_CODE).filter((f) => isOn(spec, f) && FEATURE_CODE[f]![key]).map((f) => FEATURE_CODE[f]![key]!);
  const drops = new Set(blocks.flatMap((b) => b.drops ?? []));
  const all = <K extends 'imports' | 'top' | 'setup' | 'before' | 'after'>(k: K): string[] => [...(meta[k] ?? []).filter((l) => !drops.has(l)), ...blocks.flatMap((b) => b[k] ?? [])];
  const route = Object.entries(spec.routes ?? {}).find(([, r]) => r?.file === file);
  const name = componentName(key, !!route);
  const wrap = blocks.find((b) => b.wrap)?.wrap ?? meta.wrap ?? ['<>', '</>'];

  // The elements of this file as a tree: an element sits inside the nearest element whose id it extends.
  const ids = Object.keys(spec.nodes ?? {}).filter((id) => fileOfNode(id) === file && inCode(spec, id));
  const here = new Set(ids);
  const parentOf = (id: NodeId): NodeId | undefined => {
    for (let cut = id.lastIndexOf('.'); cut > 0; cut = id.lastIndexOf('.', cut - 1)) if (here.has(id.slice(0, cut))) return id.slice(0, cut);
    return undefined;
  };
  const children = new Map<NodeId | undefined, NodeId[]>();
  for (const id of ids) {
    const p = parentOf(id);
    children.set(p, [...(children.get(p) ?? []), id]);
  }

  // Siblings read top to bottom the way a screen does: badge, title, text, the rest as the app lists them, buttons, small print.
  for (const [parent, list] of children) {
    const at = new Map(list.map((id, i) => [id, i]));
    const groupAt = new Map<string, number>();
    for (const id of list) if (!groupAt.has(groupOf(id))) groupAt.set(groupOf(id), at.get(id)!);
    const key = (id: NodeId): number[] => {
      const r = rank(id, spec.nodes[id] ?? {});
      return [r === 9 ? 1 : 0, groupAt.get(groupOf(id))!, r, at.get(id)!];
    };
    children.set(parent, [...list].sort((a, b) => {
      const ka = key(a);
      const kb = key(b);
      for (let i = 0; i < ka.length; i++) if (ka[i] !== kb[i]) return ka[i]! - kb[i]!;
      return 0;
    }));
  }

  const body: string[] = [];
  const nodeAt: Record<NodeId, number> = {};
  const emit = (id: NodeId, indent: string) => {
    const props = spec.nodes[id] ?? {};
    if (props.hidden === true) return;
    const { tag, open, text } = openTag(id, props);
    const kids = children.get(id) ?? [];
    const extra = [...(meta.inside?.[id] ?? []).filter((l) => !drops.has(l)), ...blocks.flatMap((b) => b.inside?.[id] ?? [])];
    nodeAt[id] = body.length;
    if (!kids.length && !extra.length) {
      body.push(text ? `${indent}${open}>${text}</${tag}>` : `${indent}${open} />`);
      return;
    }
    body.push(`${indent}${open}>`);
    if (text) body.push(`${indent}  ${text}`);
    for (const kid of kids) emit(kid, indent + '  ');
    for (const line of extra) body.push(`${indent}  ${line}`);
    body.push(`${indent}</${tag}>`);
  };
  const jsx: string[] = [];
  const pad = '      ';
  for (const line of all('before')) body.push(pad + line);
  for (const id of children.get(undefined) ?? []) emit(id, pad);
  for (const line of all('after')) body.push(pad + line);
  jsx.push(`    ${wrap[0]}`, ...body, `    ${wrap[1]}`);

  const setup = all('setup');
  const top = [meta.top ?? [], ...blocks.map((b) => b.top ?? [])].filter((t) => t.length).flatMap((t, i) => (i ? ['', ...t] : t));
  const used = [...jsx, ...setup, ...top].join('\n');
  const kit = UI_KIT.filter((c) => new RegExp(`<${c}[\\s.>/]`).test(used));
  const router = [...(route ? ['createFileRoute'] : []), ...(/<Link[\s>]/.test(used) ? ['Link'] : [])];
  const authored = all('imports');
  const fromReact = authored.filter((l) => l.endsWith("from 'react';"));
  const imports = [
    ...fromReact,
    ...(router.length ? [`import { ${router.join(', ')} } from '@tanstack/react-router';`] : []),
    ...(kit.length ? [`import { ${kit.join(', ')} } from '@povio/ui';`] : []),
    ...authored.filter((l) => !fromReact.includes(l)),
  ];

  const lines: string[] = [...imports];
  if (imports.length) lines.push('');
  if (top.length) lines.push(...top, '');
  if (route) {
    const [path, r] = route;
    lines.push(`export const Route = createFileRoute('${path}')({`, `  component: ${name},`, `  staticData: { title: '${String(r.title ?? '').replace(/'/g, "\\'")}', auth: '${r.auth ?? 'public'}'${r.nav ? ', nav: true' : ''} },`, '});', '');
  }
  lines.push(`${route ? '' : 'export '}function ${name}() {`, ...setup.map((l) => `  ${l}`), '  return (');
  const jsxStart = lines.length + 1;
  lines.push(...jsx, '  );', '}');
  const nodeLine: Record<NodeId, number> = {};
  for (const [id, index] of Object.entries(nodeAt)) nodeLine[id] = jsxStart + 1 + index;
  return { lines, nodeLine };
}
