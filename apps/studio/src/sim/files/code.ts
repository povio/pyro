/**
 * The files of the demo repo that are not React: theme, database schema, API handlers, tests,
 * Studio's own files, and the few files every app repo has. Each is written from the spec.
 */
import type { ApiId, ApiSpec, AppSpec, ColumnSpec, DataSpec, Json, TestPlan } from '@/model/types';

// ───────────────────────────── fixed files ─────────────────────────────

export const FIXED_FILES: Record<string, string[]> = {
  'package.json': [
    '{',
    '  "name": "acme-web",',
    '  "private": true,',
    '  "type": "module",',
    '  "workspaces": ["apps/*"],',
    '  "scripts": {',
    '    "dev": "robodev dev",',
    '    "build": "bun run --filter \'*\' build",',
    '    "test:e2e": "pyro test tests/e2e"',
    '  },',
    '  "dependencies": {',
    '    "@povio/ui": "^6.0.0",',
    '    "@robodev/database": "^2.3.0",',
    '    "@robodev/server": "^2.3.0",',
    '    "@tanstack/react-router": "^1.120.0",',
    '    "react": "^19.0.0",',
    '    "react-dom": "^19.0.0"',
    '  },',
    '  "devDependencies": {',
    '    "@povio/pyro": "^0.1.0",',
    '    "tailwindcss": "^4.1.0",',
    '    "typescript": "^5.8.0",',
    '    "vite": "^7.0.0"',
    '  }',
    '}',
  ],
  'apps/fe/src/main.tsx': [
    "import { StrictMode } from 'react';",
    "import { createRoot } from 'react-dom/client';",
    "import { RouterProvider, createRouter } from '@tanstack/react-router';",
    "import { routeTree } from './routeTree.gen';",
    "import './styles/theme.css';",
    '',
    'const router = createRouter({ routeTree });',
    '',
    "createRoot(document.getElementById('root')!).render(",
    '  <StrictMode>',
    '    <RouterProvider router={router} />',
    '  </StrictMode>,',
    ');',
  ],
  // `pyroStudio()` is the plugin "Add Pyro Studio" puts in (SETUP_STEPS in sim/world/starter.ts): it lets Studio open a screen in a state.
  'apps/fe/vite.config.ts': [
    "import { pyroStudio } from '@povio/pyro/vite';",
    "import tailwindcss from '@tailwindcss/vite';",
    "import { tanstackRouter } from '@tanstack/router-plugin/vite';",
    "import react from '@vitejs/plugin-react';",
    "import { defineConfig } from 'vite';",
    '',
    'export default defineConfig({',
    '  plugins: [tanstackRouter(), react(), tailwindcss(), pyroStudio()],',
    "  resolve: { alias: { '@': new URL('./src', import.meta.url).pathname } },",
    "  server: { proxy: { '/api': 'http://localhost:8787' } },",
    '});',
  ],
  'README.md': [
    '# Acme web',
    '',
    'Built with React, Vite, Tailwind and Povio UI in `apps/fe`, a Robodev backend in',
    '`apps/robodev-be`, the database schema in `robodev/database.ts`.',
    '',
    '- `bun run dev` starts the app and a local database.',
    '- `bun run test:e2e` runs the end-to-end tests in `tests/e2e`.',
    '- `.pyro-studio/` holds what Pyro Studio keeps with the code: states, canvas pages, demos and plans.',
  ],
};

// ───────────────────────────── theme ─────────────────────────────

export function themeFile(tokens: AppSpec['tokens']): string[] {
  return ["@import 'tailwindcss';", '', '@theme {', ...Object.entries(tokens ?? {}).map(([name, value]) => `  ${name}: ${value};`), '}'];
}

// ───────────────────────────── database ─────────────────────────────

const str = (s: string): string => `'${String(s ?? '').replace(/\\/g, '\\\\').replace(/'/g, "\\'")}'`;

function defaultCall(c: ColumnSpec): string {
  const d = c.default?.trim();
  if (!d) return '';
  if (/^(now\(\)|current_timestamp)$/i.test(d)) return '.defaultNow()';
  if (/^-?\d+(\.\d+)?$/.test(d) && c.type !== 'text') return `.default(${d})`;
  if (d === 'true' || d === 'false') return `.default(${d})`;
  const quoted = /^'(.*)'$/.exec(d) ?? /^"(.*)"$/.exec(d);
  if (quoted) return `.default(${str(quoted[1]!)})`;
  if (/\(.*\)$/.test(d)) return `.default(sql\`${d}\`)`;
  return `.default(${str(d)})`;
}
function columnCode(c: ColumnSpec): string {
  let s = `${c.type}()`;
  if (c.pk) s += '.primaryKey()';
  if (c.unique) s += '.unique()';
  if (c.enum?.length) s += `.enum([${c.enum.map(str).join(', ')}])`;
  if (c.ref) s += `.references(() => ${c.ref.table}.${c.ref.column}${c.ref.onDelete ? `, { onDelete: ${str(c.ref.onDelete)} }` : ''})`;
  s += defaultCall(c);
  if (c.nullable) s += '.nullable()';
  return s;
}

export function databaseFile(data: DataSpec): string[] {
  // Tolerates half-written tables: describing an edit must never throw.
  const tables = Object.entries(data?.tables ?? {}).map(([name, t]) => [name, { ...t, columns: t?.columns ?? {} }] as const);
  const types = [...new Set(tables.flatMap(([, t]) => Object.values(t.columns).map((c) => c.type)))].sort();
  const usesSql = tables.some(([, t]) => Object.values(t.columns).some((c) => defaultCall(c).includes('sql`')));
  const lines = [`import { ${[...types, ...(usesSql ? ['sql'] : []), 'table'].join(', ')} } from '@robodev/database';`];
  for (const [name, t] of tables) {
    lines.push('');
    if (t.note) lines.push(`/** ${t.note} */`);
    lines.push(`export const ${name} = table(${str(name)}, {`);
    for (const [col, c] of Object.entries(t.columns)) lines.push(`  ${col}: ${columnCode(c)},${c.note ? ` // ${c.note}` : ''}`);
    lines.push('});');
  }
  return lines;
}

// ───────────────────────────── API handlers ─────────────────────────────

const HANDLER_NAMES: Record<ApiId, string> = {
  'GET /api/plans': 'listPlans',
  'POST /api/checkout': 'createSubscription',
  'GET /api/me': 'getMe',
  'GET /api/team/members': 'listMembers',
  'POST /api/team/invite': 'inviteTeammate',
  'POST /api/team/invites': 'inviteTeammates',
  'GET /api/team/invites': 'listInvites',
  'GET /api/billing/invoices': 'listInvoices',
  'POST /api/auth/sign-in': 'signIn',
  'GET /api/onboarding': 'getOnboarding',
  'POST /api/onboarding/complete': 'completeStep',
  'GET /api/usage': 'getUsage',
};
const VERBS: Record<ApiSpec['method'], string> = { GET: 'get', POST: 'create', PATCH: 'update', DELETE: 'delete' };
const camel = (s: string): string => s.replace(/[^a-zA-Z0-9]+(.)?/g, (_, c: string | undefined) => (c ? c.toUpperCase() : ''));
const handlerName = (id: ApiId, api: ApiSpec): string => HANDLER_NAMES[id] ?? VERBS[api.method] + camel('-' + api.path.replace(/^\/api\//, ''));

function handler(id: ApiId, raw: ApiSpec, only: boolean): string[] {
  const api: ApiSpec = { ...raw, method: raw.method ?? 'GET', path: raw.path ?? '', summary: raw.summary ?? '', auth: raw.auth ?? 'public', reads: raw.reads ?? [], writes: raw.writes ?? [], usedBy: raw.usedBy ?? [] };
  const name = handlerName(id, api);
  const flags = Object.entries(api.flags ?? {}).filter(([flag]) => flag !== 'handlesEmpty');
  const options = [`auth: ${str(api.auth)}`, ...flags.map(([flag, on]) => `${flag}: ${on}`)].join(', ');
  const usedBy = api.usedBy.length ? ` Called from ${api.usedBy.join(', ')}.` : '';
  const takesReq = api.method !== 'GET' || api.auth !== 'public';
  const lines = [
    `/** ${api.summary}.${usedBy} */`,
    `export ${only ? 'default' : `const ${name}Route =`} api.${api.method.toLowerCase()}(${str(api.path)}, { ${options} }, ${name});`,
    '',
    `async function ${name}(${takesReq ? 'req' : ''}) {`,
  ];
  if (id === 'GET /api/plans') {
    lines.push('  const rows = await db.select().from(plans).orderBy(plans.sort);');
    // The bug of ACME-169: without the guard an empty table throws on `rows[0]`.
    if (api.flags?.handlesEmpty) lines.push('  if (rows.length === 0) return [];');
    lines.push(
      '',
      '  // The page header says "from $0": the lowest price of all plans.',
      '  // Rows come back sorted (see plans.sort), so that is the price',
      '  // of the first row.',
      '  const cheapest = rows[0].price_monthly;',
      '  return rows.map((plan) => ({ ...plan, from: cheapest }));',
      '}',
    );
    return lines;
  }
  const vars = api.reads.map((t) => `${camel(t)}Rows`);
  api.reads.forEach((t, i) => lines.push(`  const ${vars[i]} = await db.select().from(${t})${api.auth === 'public' ? '' : `.where(visibleTo(req.user, ${t}))`};`));
  if (api.auth === 'admin') lines.push("  if (req.user.role !== 'admin') throw api.forbidden('Only admins can do this');");
  for (const t of api.writes) {
    if (api.method === 'DELETE') lines.push(`  await db.delete(${t}).where(matches(${t}, req.params));`);
    else if (api.method === 'PATCH') lines.push(`  await db.update(${t}).set(req.body).where(matches(${t}, req.params));`);
    else lines.push(`  await db.insert(${t}).values(forInsert(${t}, req.body${vars.length ? `, { ${vars.join(', ')} }` : ''}));`);
  }
  lines.push(api.method === 'GET' ? `  return ${vars.length > 1 ? `{ ${vars.join(', ')} }` : (vars[0] ?? '{}')};` : '  return { ok: true };', '}');
  return lines;
}

export function apiFile(spec: AppSpec, file: string): string[] {
  const apis = Object.entries(spec.api ?? {}).filter(([, a]) => a?.file === file);
  const tables = [...new Set(apis.flatMap(([, a]) => [...(a.reads ?? []), ...(a.writes ?? [])]))];
  const generic = apis.filter(([id]) => id !== 'GET /api/plans').map(([, a]) => ({ ...a, reads: a.reads ?? [], writes: a.writes ?? [] }));
  const helpers = [
    ...(generic.some((a) => a.writes.length && a.method !== 'PATCH' && a.method !== 'DELETE') ? ['forInsert'] : []),
    ...(generic.some((a) => a.writes.length && (a.method === 'PATCH' || a.method === 'DELETE')) ? ['matches'] : []),
    ...(generic.some((a) => a.reads.length && a.auth !== 'public') ? ['visibleTo'] : []),
  ];
  const lines = [`import { ${['api', ...helpers].join(', ')} } from '@robodev/server';`, "import { db } from '@robodev/database';"];
  if (tables.length) lines.push(`import { ${tables.join(', ')} } from '${'../'.repeat(file.split('/').length - 1)}robodev/database';`);
  for (const [id, a] of apis) lines.push('', ...handler(id, a, apis.length === 1));
  return lines;
}

// ───────────────────────────── tests ─────────────────────────────

export function testFile(plan: TestPlan): string[] {
  const steps = (plan.steps ?? []).filter(Boolean);
  const usesStudio = steps.some((s) => /\bstudio\./.test(s.code ?? ''));
  const lines = [`import { test, expect${usesStudio ? ', studio' : ''} } from '@povio/pyro/test';`, ''];
  if (plan.origin) lines.push(`// From ${plan.origin.ticket}, acceptance criterion ${plan.origin.criterion + 1}.`);
  if (plan.draft) lines.push('// Draft: not run until it is accepted.');
  if (plan.flaky) lines.push('test.describe.configure({ retries: 2 }); // flaky');
  lines.push(`${plan.draft ? 'test.fixme' : 'test'}(${str(plan.title)}, async ({ page }) => {`);
  for (const s of steps) lines.push(`  // ${s.text ?? ''}`, `  ${s.code ?? ''}`);
  lines.push('});');
  return lines;
}

// ───────────────────────────── .pyro-studio ─────────────────────────────

const key = (k: string): string => (/^[A-Za-z_$][\w$]*$/.test(k) ? k : str(k));
function inline(v: Json): string {
  if (v === null) return 'null';
  if (typeof v === 'string') return str(v);
  if (typeof v !== 'object') return String(v);
  if (Array.isArray(v)) return `[${v.map(inline).join(', ')}]`;
  const entries = Object.entries(v).filter(([, x]) => x !== undefined);
  return entries.length ? `{ ${entries.map(([k, x]) => `${key(k)}: ${inline(x)}`).join(', ')} }` : '{}';
}
/** A value as TypeScript: on one line while it fits, one entry per line when it does not. */
function literal(v: Json, indent: string, expand = false): string {
  const flat = inline(v);
  if (v === null || typeof v !== 'object' || (!expand && flat.length + indent.length <= 96)) return flat;
  const inner = indent + '  ';
  if (Array.isArray(v)) return `[\n${v.map((x) => `${inner}${literal(x, inner)},`).join('\n')}\n${indent}]`;
  return `{\n${Object.entries(v).filter(([, x]) => x !== undefined).map(([k, x]) => `${inner}${key(k)}: ${literal(x, inner)},`).join('\n')}\n${indent}}`;
}

/** `export default defineState({...})` / `defineDemo({...})`. */
export function defineFile(fn: 'defineState' | 'defineDemo', value: Json): string[] {
  return [`import { ${fn} } from '@povio/pyro/studio';`, '', ...`export default ${fn}(${literal(value, '', true)});`.split('\n')];
}
function inlineJson(v: Json): string {
  if (v === null || typeof v !== 'object') return JSON.stringify(v);
  if (Array.isArray(v)) return `[${v.map(inlineJson).join(', ')}]`;
  const entries = Object.entries(v).filter(([, x]) => x !== undefined);
  return entries.length ? `{ ${entries.map(([k, x]) => `${JSON.stringify(k)}: ${inlineJson(x)}`).join(', ')} }` : '{}';
}
function prettyJson(v: Json, indent: string, expand = false): string {
  const flat = inlineJson(v);
  if (v === null || typeof v !== 'object' || (!expand && flat.length + indent.length <= 96)) return flat;
  const inner = indent + '  ';
  const items = Array.isArray(v) ? v.map((x) => `${inner}${prettyJson(x, inner)}`) : Object.entries(v).filter(([, x]) => x !== undefined).map(([k, x]) => `${inner}${JSON.stringify(k)}: ${prettyJson(x, inner)}`);
  if (!items.length) return flat;
  return `${Array.isArray(v) ? '[' : '{'}\n${items.join(',\n')}\n${indent}${Array.isArray(v) ? ']' : '}'}`;
}
/** Pretty JSON: one entry per line, except values short enough to read on one line. */
export const jsonFile = (value: Json): string[] => prettyJson(value, '', true).split('\n');
