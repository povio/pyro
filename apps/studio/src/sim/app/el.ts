/**
 * The element tree a screen of the simulated app is made of. Plain data, no React.
 * One tree, three uses: rendered for people (view.tsx), queried by role and accessible
 * name (the test runner), walked for layers and hit-testing (Design mode).
 */
import type { AriaRole, Json, NodeId, RoutePath } from '@/model/types';

export type ElRole =
  | AriaRole
  | 'region' | 'img' | 'list' | 'listitem' | 'navigation' | 'banner' | 'main' | 'contentinfo'
  | 'status' | 'progressbar' | 'radiogroup' | 'group';

/** What a click does. Interpreted by `dispatch` (core.ts), never by the element itself. */
export type Act =
  /** Open another screen, optionally setting app variables on the way (the chosen plan). */
  | { goto: RoutePath; set?: Record<string, Json> }
  /** Set app variables. `null` removes one. */
  | { set: Record<string, Json> }
  /** Send a form. `to` is where a success leads; `with` are extra values. */
  | { submit: string; to?: RoutePath; with?: Record<string, Json> };

export interface El {
  tag: string;
  cls?: string;
  style?: Record<string, string | number>;
  text?: string;
  children?: El[];
  /** Accessible role and name. The name defaults to the visible text. */
  role?: ElRole;
  name?: string;
  /** The editable element it is (data-node). */
  node?: NodeId;
  act?: Act;
  /** Form controls: the app variable that holds the value. */
  field?: string;
  value?: string;
  placeholder?: string;
  input?: 'text' | 'password' | 'multiline';
  disabled?: boolean;
  /** In the tree (Layers shows it) but not on the screen: not drawn, not found by tests. */
  hidden?: boolean;
  /** switch and radio: on or off. */
  checked?: boolean;
  /** The nav entry of the current screen. */
  current?: boolean;
  /** tag 'icon': the lucide icon to draw. */
  icon?: string;
  /** progressbar: 0..100. */
  progress?: number;
  /** App chrome (header, footer): its links are left out of the user flow. */
  chrome?: boolean;
}

const squash = (s: string) => s.replace(/\s+/g, ' ').trim();

/** Visible text of an element and everything in it, whitespace collapsed. */
export function textOf(el: El): string {
  const parts: string[] = [];
  const walk = (x: El) => {
    if (x.hidden || x.tag === 'icon' || x.role === 'img') return;
    if (x.text) parts.push(x.text);
    if (x.children) for (const c of x.children) walk(c);
  };
  walk(el);
  return squash(parts.join(' '));
}

/** Accessible name: the explicit one, else the visible text. */
export function nameOf(el: El): string {
  return squash(el.name ?? textOf(el));
}

/** Every visible element that matches, in document order. Hidden subtrees are skipped. */
export function findAll(root: El, match: (el: El) => boolean): El[] {
  const out: El[] = [];
  const walk = (x: El) => {
    if (x.hidden) return;
    if (match(x)) out.push(x);
    if (x.children) for (const c of x.children) walk(c);
  };
  walk(root);
  return out;
}

export function byRole(root: El, role: ElRole, name?: string): El[] {
  const want = name === undefined ? undefined : squash(name);
  return findAll(root, (x) => x.role === role && (want === undefined || nameOf(x) === want));
}

/** The region with this accessible name (a plan card is a region named after its plan). */
export function regionOf(root: El, name: string): El | undefined {
  return byRole(root, 'region', name)[0];
}

/** The form control with this label. */
export function fieldOf(root: El, label: string): El | undefined {
  const want = squash(label);
  return findAll(root, (x) => x.field !== undefined && x.role === 'textbox' && nameOf(x) === want)[0];
}

/** The separate pieces of visible text, for "the closest text that was there". */
export function textPieces(root: El): string[] {
  return findAll(root, (x) => !!x.text && x.tag !== 'icon' && x.role !== 'img').map((x) => squash(x.text ?? '')).filter(Boolean);
}

/** Every element, hidden ones included, with the chain of elements above it. */
export function walk(root: El, visit: (el: El, parents: El[]) => void): void {
  const go = (x: El, parents: El[]) => {
    visit(x, parents);
    if (x.children) {
      const next = [...parents, x];
      for (const c of x.children) go(c, next);
    }
  };
  go(root, []);
}
