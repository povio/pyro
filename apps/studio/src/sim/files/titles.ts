/**
 * One plain sentence for one edit, the way a designer would say it:
 * "Pro card padding 24 → 16", "Add table invites", "Turn on: Monthly/Yearly switch on pricing".
 */
import { deepEqual } from '@/model/spec';
import type { AppSpec, Conflict, Json, NodeId, Path } from '@/model/types';
import { FEATURES, TOKEN_GROUPS } from '@/sim/world/base';

const cap = (s: string): string => s.charAt(0).toUpperCase() + s.slice(1);
const words = (s: string): string => s.replace(/[-_]+/g, ' ').replace(/([a-z])([A-Z])/g, '$1 $2').toLowerCase();
const BUTTON_WORDS = new Set(['cta', 'submit', 'button', 'btn', 'action']);
const VERB_BUTTONS = new Set(['pay', 'save', 'cancel', 'send', 'retry', 'resend', 'revoke', 'confirm', 'continue', 'upgrade']);
const CONTAINERS = new Set(['card', 'panel', 'section', 'item', 'tab', 'step', 'field', 'stat', 'link', 'meter', 'feature']);

/** A readable name for a UI element: `pricing.card.pro.cta` → "Pro button", `team.invite.submit` → "Invite button". */
export function nodeLabel(id: NodeId): string {
  const segs = id.split('.').filter(Boolean);
  const last = segs[segs.length - 1];
  const prev = segs[segs.length - 2];
  if (!last) return id;
  if (!prev) return cap(words(last));
  if (/^\d+$/.test(last)) return `${cap(words(prev))} ${last}`;
  if (VERB_BUTTONS.has(last)) return `${cap(words(last))} button`;
  // `pricing.card.pro`: the name comes after the kind.
  if (CONTAINERS.has(prev)) return `${cap(words(last))} ${prev}`;
  return `${cap(words(prev))} ${BUTTON_WORDS.has(last) ? 'button' : words(last)}`;
}

type Obj = { [key: string]: Json };
const isObj = (v: Json | undefined): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);
const list = (v: Json | undefined): Json[] => (Array.isArray(v) ? v : []);
const QUOTED = new Set(['text', 'label', 'placeholder', 'title', 'name', 'description', 'summary', 'narration', 'href']);
function show(v: Json | undefined, prop = ''): string {
  if (v === undefined) return 'nothing';
  if (v === null) return 'empty';
  if (typeof v === 'string') return QUOTED.has(prop) ? `"${v}"` : v;
  if (typeof v === 'object') return Array.isArray(v) ? v.map((x) => show(x)).join(', ') : '…';
  return String(v);
}
/** The keys two objects differ in. */
const changedKeys = (a: Json | undefined, b: Json | undefined): string[] => [...new Set([...Object.keys(isObj(a) ? a : {}), ...Object.keys(isObj(b) ? b : {})])].filter((k) => !deepEqual((a as Obj | undefined)?.[k], (b as Obj | undefined)?.[k]));
const str = (v: Json | undefined, fallback: string): string => (typeof v === 'string' && v ? v : fallback);
const field = (v: Json | undefined, name: string): Json | undefined => (isObj(v) ? v[name] : undefined);

function tokenLabel(name: string): string {
  for (const g of TOKEN_GROUPS) {
    const t = g.tokens.find((x) => x.name === name);
    if (t) return t.type === 'color' ? `${t.label} colour` : g.group === 'Radius' ? `${t.label} radius` : t.label;
  }
  const m = /^--(color|radius)-(.+)$/.exec(name);
  return m ? `${cap(words(m[2]!))} ${m[1] === 'color' ? 'colour' : 'radius'}` : name;
}

function propTitle(label: string, prop: string, before: Json | undefined, after: Json | undefined): string {
  if (prop === 'hidden') return `${after === true ? 'Hide' : 'Show'} ${label}`;
  if (prop === 'highlighted') return after ? `Highlight ${label}` : `Remove the highlight from ${label}`;
  // A card without a radius of its own takes the theme's.
  if (prop === 'radius' && (before === undefined || after === undefined)) return `${label} radius ${before === undefined ? 'from the theme' : show(before)} → ${after === undefined ? 'from the theme' : show(after)}`;
  if (after === undefined) return `Remove ${words(prop)} from ${label}`;
  if (before === undefined) return `${label} ${words(prop)} ${show(after, prop)}`;
  return `${label} ${words(prop)} ${show(before, prop)} → ${show(after, prop)}`;
}

const COLUMN_WORDS: Record<string, string> = { type: 'type', nullable: 'can be empty', default: 'default', enum: 'allowed values', ref: 'reference', unique: 'unique', pk: 'key', note: 'note' };
function columnTitle(table: string, column: string, before: Json | undefined, after: Json | undefined): string {
  if (before === undefined) return `Add column ${column} (${show(field(after, 'type'))}) to ${table}`;
  if (after === undefined) return `Remove column ${column} from ${table}`;
  return `Change column ${column} of ${table} (${changedKeys(before, after).map((k) => COLUMN_WORDS[k] ?? k).join(', ')})`;
}
function columnsTitle(table: string, before: Json | undefined, after: Json | undefined): string {
  const keys = changedKeys(before, after);
  return keys.length === 1 ? columnTitle(table, keys[0]!, field(before, keys[0]!), field(after, keys[0]!)) : `Change table ${table}`;
}

/** Titles for an edit inside a list of steps or items: add, remove or change the nth. */
function listTitle(before: Json | undefined, after: Json | undefined, say: { add: (n: number, v: Json) => string; remove: (n: number, v: Json) => string; change: (n: number, v: Json) => string; many: string }): string {
  const a = list(before);
  const b = list(after);
  let first = 0;
  while (first < a.length && first < b.length && deepEqual(a[first], b[first])) first++;
  if (b.length === a.length + 1) return say.add(first, b[first]!);
  if (b.length === a.length - 1) return say.remove(first, a[first]!);
  const differing = a.length === b.length ? a.filter((x, i) => !deepEqual(x, b[i])).length : 0;
  return differing === 1 ? say.change(first, b[first]!) : say.many;
}

function testTitle(spec: AppSpec, path: Path, before: Json | undefined, after: Json | undefined): string {
  const id = String(path[1]);
  const name = str(field(after, 'title'), spec.tests[id]?.title ?? str(field(before, 'title'), id));
  const steps = (b: Json | undefined, a: Json | undefined) =>
    listTitle(b, a, { add: (n) => `Add step ${n + 1} to "${name}"`, remove: (n) => `Remove step ${n + 1} of "${name}"`, change: (n) => `Change step ${n + 1} of "${name}"`, many: `Change the steps of "${name}"` });
  if (path.length === 2) {
    if (before === undefined) return `Add test "${name}"`;
    if (after === undefined) return `Remove test "${spec.tests[id]?.title ?? name}"`;
    const keys = changedKeys(before, after);
    if (keys.length === 1 && keys[0] === 'steps') return steps(field(before, 'steps'), field(after, 'steps'));
    if (keys.length === 1 && keys[0] === 'title') return `Rename test "${show(field(before, 'title'))}" → "${name}"`;
    if (keys.length === 1 && keys[0] === 'draft' && !field(after, 'draft')) return `Accept test "${name}"`;
    return `Change test "${name}"`;
  }
  const prop = String(path[2]);
  if (prop === 'steps') {
    if (path.length === 3) return steps(before, after);
    const n = Number(path[3]) + 1;
    if (path.length === 4 && before === undefined) return `Add step ${n} to "${name}"`;
    if (path.length === 4 && after === undefined) return `Remove step ${n} of "${name}"`;
    return `Change step ${n} of "${name}"`;
  }
  if (prop === 'title') return `Rename test "${show(before)}" → "${show(after)}"`;
  if (prop === 'draft') return after ? `Mark test "${name}" as a draft` : `Accept test "${name}"`;
  if (prop === 'flaky') return after ? `Mark test "${name}" as flaky` : `Test "${name}" is no longer flaky`;
  return `Change test "${name}"`;
}

function canvasTitle(spec: AppSpec, path: Path, before: Json | undefined, after: Json | undefined): string {
  const id = String(path[2]);
  const page = spec.studio.pages[id];
  const pageName = str(field(after, 'name'), page?.name ?? str(field(before, 'name'), id));
  const screen = (frame: Json | undefined): string => {
    const route = str(field(frame, 'route'), '');
    return spec.routes[route]?.title ?? (route || 'a screen');
  };
  const frameChange = (b: Json | undefined, a: Json | undefined): string => {
    const keys = changedKeys(b, a);
    if (keys.every((k) => k === 'x' || k === 'y')) return `Move ${screen(a)} on the canvas`;
    if (keys.every((k) => k === 'viewports')) return `Change the sizes shown for ${screen(a)}`;
    if (keys.every((k) => k === 'states')) return `Change the states shown for ${screen(a)}`;
    return `Change ${screen(a)} on the canvas`;
  };
  const frames = (b: Json | undefined, a: Json | undefined) =>
    listTitle(b, a, { add: (_, v) => `Add ${screen(v)} to the canvas`, remove: (_, v) => `Remove ${screen(v)} from the canvas`, change: (n) => frameChange(list(b)[n], list(a)[n]), many: `Rearrange the canvas page "${pageName}"` });
  const things = (what: 'note' | 'link') => (b: Json | undefined, a: Json | undefined) =>
    listTitle(b, a, { add: () => `Add a ${what} to the canvas`, remove: () => `Remove a ${what} from the canvas`, change: () => `Change a ${what} on the canvas`, many: `Change the ${what}s on the canvas` });
  if (path.length === 3) {
    if (before === undefined) return `Add canvas page "${pageName}"`;
    if (after === undefined) return `Remove canvas page "${page?.name ?? pageName}"`;
    const keys = changedKeys(before, after);
    if (keys.length === 1 && keys[0] === 'frames') return frames(field(before, 'frames'), field(after, 'frames'));
    if (keys.length === 1 && keys[0] === 'notes') return things('note')(field(before, 'notes'), field(after, 'notes'));
    if (keys.length === 1 && keys[0] === 'links') return things('link')(field(before, 'links'), field(after, 'links'));
    if (keys.length === 1 && keys[0] === 'name') return `Rename canvas page "${show(field(before, 'name'))}" → "${pageName}"`;
    return `Change canvas page "${pageName}"`;
  }
  const part = String(path[3]);
  if (part === 'name') return `Rename canvas page "${show(before)}" → "${show(after)}"`;
  if (part === 'frames') {
    if (path.length === 4) return frames(before, after);
    const frame = (page?.frames[Number(path[4])] as unknown as Json | undefined) ?? undefined;
    if (path.length === 5) return before === undefined ? `Add ${screen(after)} to the canvas` : after === undefined ? `Remove ${screen(before)} from the canvas` : frameChange(before, after);
    const prop = String(path[5]);
    if (prop === 'x' || prop === 'y') return `Move ${screen(frame)} on the canvas`;
    if (prop === 'viewports') return `Change the sizes shown for ${screen(frame)}`;
    if (prop === 'states') return `Change the states shown for ${screen(frame)}`;
    return `Change ${screen(frame)} on the canvas`;
  }
  if (part === 'notes' || part === 'links') {
    const what = part === 'notes' ? 'note' : 'link';
    if (path.length === 4) return things(what)(before, after);
    if (path.length === 5) return before === undefined ? `Add a ${what} to the canvas` : after === undefined ? `Remove a ${what} from the canvas` : `Change a ${what} on the canvas`;
    const prop = String(path[5]);
    return prop === 'x' || prop === 'y' ? `Move a ${what} on the canvas` : prop === 'text' ? 'Edit a note on the canvas' : `Change a ${what} on the canvas`;
  }
  return `Change canvas page "${pageName}"`;
}

const PLAN_STATUS: Record<string, string> = { approved: 'Plan: approved', 'changes-requested': 'Plan: changes requested', draft: 'Plan: back to draft' };
function planTitle(spec: AppSpec, path: Path, before: Json | undefined, after: Json | undefined): string {
  const ticket = String(path[2]);
  const plan = spec.studio.plans[ticket];
  const items = (b: Json | undefined, a: Json | undefined) =>
    listTitle(b, a, { add: (_, v) => `Plan: add "${show(field(v, 'title'))}"`, remove: (_, v) => `Plan: remove "${show(field(v, 'title'))}"`, change: (_, v) => `Plan: change "${show(field(v, 'title'))}"`, many: `Change the plan for ${ticket}` });
  if (path.length === 3) {
    if (before === undefined) return `Add the plan for ${ticket}`;
    if (after === undefined) return `Remove the plan for ${ticket}`;
    const keys = changedKeys(before, after);
    if (keys.length === 1 && keys[0] === 'items') return items(field(before, 'items'), field(after, 'items'));
    if (keys.includes('status')) return PLAN_STATUS[String(field(after, 'status'))] ?? `Change the plan for ${ticket}`;
    return `Change the plan for ${ticket}`;
  }
  const part = String(path[3]);
  if (part === 'status') return PLAN_STATUS[String(after)] ?? `Change the plan for ${ticket}`;
  if (part === 'items') {
    if (path.length === 4) return items(before, after);
    const item = plan?.items[Number(path[4])];
    if (path.length === 5) return before === undefined ? `Plan: add "${show(field(after, 'title'))}"` : after === undefined ? `Plan: remove "${show(field(before, 'title'))}"` : `Plan: change "${show(field(after, 'title'))}"`;
    if (String(path[5]) === 'done') return `Plan: ${after ? 'tick' : 'untick'} "${item?.title ?? 'an item'}"`;
    return `Plan: change "${item?.title ?? 'an item'}"`;
  }
  return `Change the plan for ${ticket}`;
}

/** A named thing with steps: demos. */
function demoTitle(spec: AppSpec, path: Path, before: Json | undefined, after: Json | undefined): string {
  const id = String(path[2]);
  const name = str(field(after, 'name'), spec.studio.demos[id]?.name ?? str(field(before, 'name'), id));
  if (path.length === 3) return before === undefined ? `Add demo "${name}"` : after === undefined ? `Remove demo "${name}"` : `Change demo "${name}"`;
  const part = String(path[3]);
  if (part === 'name') return `Rename demo "${show(before)}" → "${show(after)}"`;
  if (part === 'status') return `Mark demo "${name}" as ${show(after)}`;
  if (part === 'steps') {
    if (path.length === 4) return listTitle(before, after, { add: (n) => `Add step ${n + 1} to demo "${name}"`, remove: (n) => `Remove step ${n + 1} of demo "${name}"`, change: (n) => `Change step ${n + 1} of demo "${name}"`, many: `Change the steps of demo "${name}"` });
    const n = Number(path[4]) + 1;
    if (path.length === 5 && before === undefined) return `Add step ${n} to demo "${name}"`;
    if (path.length === 5 && after === undefined) return `Remove step ${n} of demo "${name}"`;
    return `Change step ${n} of demo "${name}"`;
  }
  return `Change demo "${name}"`;
}

export function titleFor(spec: AppSpec, path: Path, before: Json | undefined, after: Json | undefined): string {
  const root = String(path[0]);
  const id = String(path[1] ?? '');
  switch (root) {
    case 'nodes': {
      if (path.length < 2) return 'Change several elements';
      const label = nodeLabel(id);
      if (path.length > 2) return propTitle(label, String(path[2]), before, after);
      if (before === undefined) return `Add ${label}`;
      if (after === undefined) return `Remove ${label}`;
      const keys = changedKeys(before, after);
      return keys.length === 1 ? propTitle(label, keys[0]!, field(before, keys[0]!), field(after, keys[0]!)) : `Change ${label} (${keys.map(words).join(', ')})`;
    }
    case 'tokens': {
      if (path.length < 2) return 'Change the theme';
      const label = tokenLabel(id);
      return before === undefined ? `Add ${label} ${show(after)}` : after === undefined ? `Remove ${label}` : `${label} ${show(before)} → ${show(after)}`;
    }
    case 'features': {
      if (path.length < 2) return 'Change which features are on';
      const adds = (FEATURES as Record<string, { adds: string }>)[id]?.adds.split(/[,;]/)[0]!.trim() ?? words(id);
      return `Turn ${after === true ? 'on' : 'off'}: ${adds}`;
    }
    case 'data': {
      const table = String(path[2] ?? '');
      if (path.length < 3) return 'Change the database schema';
      if (path.length === 3) return before === undefined ? `Add table ${table}` : after === undefined ? `Remove table ${table}` : columnsTitle(table, field(before, 'columns'), field(after, 'columns'));
      if (String(path[3]) !== 'columns') return `Change table ${table}`;
      if (path.length === 4) return columnsTitle(table, before, after);
      const column = String(path[4]);
      if (path.length === 5) return columnTitle(table, column, before, after);
      const prop = String(path[5]);
      if (prop === 'nullable') return `Column ${column} of ${table} ${after ? 'can be empty' : 'is required'}`;
      if (prop === 'type') return `Column ${column} of ${table}: type ${show(before)} → ${show(after)}`;
      if (prop === 'default') return after === undefined ? `Column ${column} of ${table}: no default` : `Column ${column} of ${table}: default ${show(after)}`;
      return `Change column ${column} of ${table} (${COLUMN_WORDS[prop] ?? prop})`;
    }
    case 'api': {
      if (path.length < 2) return 'Change the APIs';
      if (path.length === 2) return before === undefined ? `Add API ${id}` : after === undefined ? `Remove API ${id}` : `Change API ${id} (${changedKeys(before, after).map(words).join(', ')})`;
      const prop = String(path[2]);
      if (prop === 'flags' && path.length >= 4) {
        const flag = String(path[3]);
        if (flag === 'handlesEmpty') return after === true ? `${id} returns an empty list when there are no rows` : `${id} no longer handles an empty table`;
        return `${id}: ${words(flag)} ${after ? 'on' : 'off'}`;
      }
      if (typeof after === 'string' && typeof before === 'string') return `${id}: ${words(prop)} ${show(before, prop)} → ${show(after, prop)}`;
      return `Change API ${id} (${words(prop === 'usedBy' ? 'used by' : prop)})`;
    }
    case 'routes': {
      if (path.length < 2) return 'Change the screens';
      const title = str(field(after, 'title'), spec.routes[id]?.title ?? str(field(before, 'title'), id));
      if (path.length === 2) return before === undefined ? `Add screen ${title} (${id})` : after === undefined ? `Remove screen ${title} (${id})` : `Change screen ${title}`;
      const prop = String(path[2]);
      if (prop === 'title') return `Rename screen "${show(before)}" → "${show(after)}"`;
      if (prop === 'nav') return after ? `Show ${title} in the navigation` : `Hide ${title} from the navigation`;
      if (prop === 'auth') return after === 'public' ? `${title} is open to everyone` : `${title} needs sign-in`;
      return `Change screen ${title}`;
    }
    case 'tests':
      return path.length < 2 ? 'Change the tests' : testTitle(spec, path, before, after);
    case 'studio': {
      const kind = String(path[1] ?? '');
      if (path.length < 3) return `Change Studio's ${kind || 'files'}`;
      const key = String(path[2]);
      switch (kind) {
        case 'states': {
          const name = str(field(after, 'name'), spec.studio.states[key]?.name ?? str(field(before, 'name'), key));
          if (path.length === 3) return before === undefined ? `Add state "${name}"` : after === undefined ? `Remove state "${name}"` : `Change state "${name}"`;
          return String(path[3]) === 'name' ? `Rename state "${show(before)}" → "${show(after)}"` : `Change state "${name}"`;
        }
        case 'pages': return canvasTitle(spec, path, before, after);
        case 'demos': return demoTitle(spec, path, before, after);
        case 'plans': return planTitle(spec, path, before, after);
        case 'whiteboards': {
          const name = str(field(after, 'name'), spec.studio.whiteboards[key]?.name ?? str(field(before, 'name'), key));
          return before === undefined && path.length === 3 ? `Add whiteboard "${name}"` : after === undefined && path.length === 3 ? `Remove whiteboard "${name}"` : `Change whiteboard "${name}"`;
        }
        default: return `Change ${path.slice(1).join(' ')}`;
      }
    }
    default:
      return `Change ${path.join(' ')}`;
  }
}

// ───────────────────────────── conflicts ─────────────────────────────

const lowerFirst = (s: string): string => s.charAt(0).toLowerCase() + s.slice(1);
const andList = (items: string[]): string => (items.length <= 1 ? (items[0] ?? '') : `${items.slice(0, -1).join(', ')} and ${items[items.length - 1]}`);
const counted = (n: number, one: string): string => `${n} ${n === 1 ? one : `${one}s`}`;

/**
 * What both sides changed, named the way a person would and without quotes: "the Pro card padding",
 * "step 3 of Upgrade to Pro from pricing", "column interval of subscriptions", "the plan for ACME-142".
 */
export function conflictSubject(c: Conflict): string {
  const [root = '', id = '', prop, ...rest] = c.path.map(String);
  const name = c.name ?? id;
  switch (root) {
    case 'nodes':
      if (!id) return 'the screens';
      // Shown or hidden, highlighted or not: the element itself is what changed.
      return prop && prop !== 'hidden' && prop !== 'highlighted' ? `the ${nodeLabel(id)} ${words(prop)}` : `the ${nodeLabel(id)}`;
    case 'tokens':
      return id ? `the ${lowerFirst(tokenLabel(id))}` : 'the theme';
    case 'features':
      return id ? `the feature ${words(id)}` : 'the features';
    case 'tests':
      if (!id) return 'the tests';
      if (prop === 'steps') return rest.length ? `step ${Number(rest[0]) + 1} of ${name}` : `the steps of ${name}`;
      if (prop === 'title') return `the name of the test ${name}`;
      return `the test ${name}`;
    case 'data': {
      const [table, part, column] = [prop, rest[0], rest[1]];
      if (table && part === 'columns' && column) return `column ${column} of ${table}`;
      return table ? `table ${table}` : 'the database schema';
    }
    case 'api':
      if (!id) return 'the APIs';
      if (prop === 'flags' && rest[0]) return `the ${words(rest[0])} switch of ${id}`;
      return prop ? `the ${prop === 'usedBy' ? 'screens that use' : words(prop)} of ${id}` : id;
    case 'routes':
      if (!id) return 'the screens';
      return prop ? `the ${prop === 'nav' ? 'navigation item' : words(prop)} of the screen ${name}` : `the screen ${name}`;
    case 'studio': {
      const key = prop ?? '';
      const named = c.name ?? key;
      if (id === 'plans') return `the plan for ${key}`;
      if (id === 'states') return `the state ${named}`;
      if (id === 'pages') return `the canvas page ${named}`;
      if (id === 'demos') return `the demo ${named}`;
      if (id === 'whiteboards') return `the whiteboard ${named}`;
      return "Studio's files";
    }
    default: {
      // "Primary colour #2f6bff → #7c3aed" → "the primary colour"
      const m = /^(.*?\S)\s+(".*"|\S+)\s+→\s+/s.exec(c.title);
      return m ? `the ${lowerFirst(m[1]!)}` : lowerFirst(c.title.replace(/["“”]/g, ''));
    }
  }
}

/** A value as a few words when it is short enough to show: 16, 14px, #2f6bff, "Upgrade to Pro", a step's "Click Upgrade on the Pro card". */
function shortValue(v: Json | undefined): string | undefined {
  if (v === null) return 'empty';
  if (typeof v === 'number') return String(v);
  if (typeof v === 'string') return v.length <= 24 && /^[#\d-]|^\S+$/.test(v) ? v : v.length <= 48 ? `"${v}"` : undefined;
  if (isObj(v) && typeof v.text === 'string' && v.text.length <= 60) return `"${v.text}"`;
  return undefined;
}
/** What one side did to a structured value, in a few words: "changed its padding and gap", "added 2 items". */
function changedWords(base: Json | undefined, v: Json): string {
  if (Array.isArray(v) && Array.isArray(base)) {
    if (v.length > base.length) return `added ${counted(v.length - base.length, 'item')}`;
    if (v.length < base.length) return `removed ${counted(base.length - v.length, 'item')}`;
    const changed = v.filter((x, i) => !deepEqual(x, base[i])).length;
    return changed ? `changed ${counted(changed, 'item')}` : 'changed it';
  }
  if (isObj(v) && isObj(base)) {
    const keys = changedKeys(base, v);
    return keys.length && keys.length <= 3 ? `changed its ${andList(keys.map(words))}` : 'changed it';
  }
  return 'changed it';
}
/** One side of a conflict: its value when that is short, and what it did in a few words. */
function sideOf(c: Conflict, v: Json | undefined): { value?: string; did: string } {
  if (v === undefined) return { did: 'removed it' };
  const prop = String(c.path[c.path.length - 1]);
  if (typeof v === 'boolean') {
    if (prop === 'hidden') return { did: v ? 'hid it' : 'showed it' };
    if (prop === 'highlighted') return { did: v ? 'highlighted it' : 'took the highlight off' };
    return { did: `turned it ${v ? 'on' : 'off'}` };
  }
  const value = shortValue(v);
  if (value !== undefined) return { value, did: c.base === undefined ? `added ${value}` : `set it to ${value}` };
  return { did: c.base === undefined ? 'added it' : changedWords(c.base, v) };
}

/**
 * A conflict as one plain sentence: the thing, then both values when they are short ("Both changed the Pro card
 * padding: main has 16, yours 12."), or what each side did ("Both changed the plan for ACME-142: main changed its
 * status, yours changed its items."). `theirs` names the other side: "main", or "the pushed change".
 */
export function conflictWords(c: Conflict, theirs: string): string {
  const who = /^The /.test(theirs) ? lowerFirst(theirs) : theirs;
  const t = sideOf(c, c.theirs);
  const m = sideOf(c, c.mine);
  if (t.value !== undefined && m.value !== undefined) return `Both changed ${conflictSubject(c)}: ${who} has ${t.value}, yours ${m.value}.`;
  return `Both changed ${conflictSubject(c)}: ${who} ${t.did}, yours ${m.did}.`;
}
