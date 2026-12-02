// Native stateful agent CLI for Pyro (`agent-browser`-compatible UX):
//   pyro open https://example.com
//   pyro snapshot -i
//   pyro click @e3
//   pyro fill @e4 "hello" --submit
//   pyro pdf out.pdf
//   pyro close
//
// Backed by `@povio/pyro/agent` (`createBrowserTools`) in a per-session
// background daemon, so it runs on Node >= 22 and Bun with zero Chromium
// or Playwright dependency.
import fs from 'node:fs';
import path from 'node:path';
import { toolResultText, type ToolResult } from '../agent/content.js';
import type { BrowserToolsOptions } from '../agent/index.js';
import { originList } from '../agent/origins.js';
import {
  ensureDaemon,
  isAlive,
  listSessionNames,
  readSession,
  removeSessionFile,
  sendRequest,
  sessionName,
  type SessionRecord,
} from './daemon.js';

export const AGENT_CLI_COMMANDS = new Set([
  'open',
  'goto',
  'snapshot',
  'click',
  'dblclick',
  'fill',
  'type',
  'press',
  'select',
  'hover',
  'drag',
  'wait',
  'get',
  'screenshot',
  'pdf',
  'tab',
  'back',
  'dialog',
  'upload',
  'resize',
  'console',
  'network',
  'js',
  'close',
  'sessions',
]);

export const HELP = `usage: pyro <command> [args...] [options]

Stateful browser CLI for AI agents (auto-starts a background session daemon;
refs accept both @e12 and e12):

navigation & inspection:
  open, goto <url>              Open a URL in the current tab
  back                          Go back in tab history
  snapshot [-i|--interactive]   Accessibility tree with element refs (-i: refs only)
  get text [ref]                Visible text of the page or one element
  get url | title               Current page URL or title
  get box <ref...>              Element bounding boxes (CSS and device pixels)
  console [--errors]            Console messages of the current tab
  network [--static]            Network requests of the current tab

interaction:
  click <ref> [--double] [--button left|right|middle]
  dblclick <ref>                Double-click an element by ref
  fill <ref> <text> [--submit]  Replace text in an editable element
  type <ref> <text> [--submit] [--slowly]
  press <key>                   Press a key or chord (Enter, Escape, Control+a)
  select <ref> <value...>       Select dropdown option(s)
  hover <ref>                   Hover an element
  drag <fromRef> <toRef>        Drag one element onto another
  wait <ms> | --text <str> | --text-gone <str>
  dialog <accept|dismiss> [text]  Answer an open alert/confirm/prompt
  upload <file...>              Upload file(s) to an open file chooser
  js <expr> [--ref <ref>]       Evaluate JS in the current page

capture & tabs:
  screenshot [path] [--full] [--ref <ref>] [--jpeg]
  pdf [path]                    Save the current page as a PDF
  resize <w> <h> [--dpr <n>]    Resize viewport in CSS pixels
  tab [list | new [url] | <index> | close [index]]

sessions:
  sessions                      List running sessions
  close [--all]                 Close the session browser and stop its daemon

global options (before or after the command):
  -s, --session <name>          Session name (default $PYRO_SESSION or "default")
  --json                        Print machine-readable JSON
  --no-snapshot                 Omit the page snapshot after actions
  --profile <name>              Start session in a stored identity
  --profile-dir <dir>           Stored identities directory (default ~/.pyro/profiles)
  --isolated                    Do not write to the profile directory
  --fork                        Launch pyro serve --fork
  --ws <url>                    Connect to an existing pyro serve
  --viewport <w>x<h>            Initial viewport (default 1280x720)
  --device-scale-factor <n>     Device pixel ratio (0.5..8)
  --user-agent <string>         User agent for new contexts
  --proxy <url>                 HTTP proxy URL
  --allowed-origins <list>      Comma-separated allowed origins
  --blocked-origins <list>      Comma-separated blocked origins
  --output-dir <dir>            Directory for captures/downloads
  --idle-timeout <sec>          Daemon idle shutdown in seconds (default 1800)
  -h, --help                    Show help`;

const GLOBAL_VALUE_FLAGS = new Set([
  'session',
  'ws',
  'viewport',
  'device-scale-factor',
  'user-agent',
  'proxy',
  'timeout-action',
  'timeout-navigation',
  'profile-dir',
  'profile',
  'allowed-origins',
  'blocked-origins',
  'output-dir',
  'idle-timeout',
]);

const GLOBAL_BOOL_FLAGS = new Set(['json', 'no-snapshot', 'fork', 'isolated', 'help']);

const CMD_VALUE_FLAGS = new Set(['button', 'text', 'text-gone', 'ref', 'dpr', 'out']);
const CMD_BOOL_FLAGS = new Set(['interactive', 'double', 'submit', 'slowly', 'full', 'full-page', 'jpeg', 'errors', 'static', 'all']);

type ParsedCli = {
  command: string;
  positionals: string[];
  globalValues: Map<string, string>;
  globalFlags: Set<string>;
  cmdValues: Map<string, string>;
  cmdFlags: Set<string>;
};

export function normalizeRef(raw: string): string {
  const trimmed = raw.trim();
  return trimmed.startsWith('@') ? trimmed.slice(1) : trimmed;
}

const INTERACTIVE_ROLE_RE =
  /^\s*-\s+(?:button|link|textbox|searchbox|checkbox|radio|combobox|listbox|option|menuitem|menuitemcheckbox|menuitemradio|tab|switch|slider|spinbutton|treeitem|gridcell)\b.*\[ref=e\d+\]/;

export function filterInteractiveSnapshot(text: string): string {
  const lines = text.split('\n');
  const out: string[] = [];
  let inCode = false;
  for (const line of lines) {
    if (line.trimStart().startsWith('```')) {
      inCode = !inCode;
      out.push(line);
      continue;
    }
    if (!inCode) {
      out.push(line);
    } else if (INTERACTIVE_ROLE_RE.test(line)) {
      out.push(line);
    }
  }
  return out.join('\n');
}

export function wrapJsExpression(expr: string, hasRef: boolean): string {
  const trimmed = expr.trim();
  if (/^(?:async\s+)?(?:\([^)]*\)\s*=>|[A-Za-z_$][\w$]*\s*=>|function\b)/.test(trimmed)) {
    return trimmed;
  }
  return hasRef ? `(element) => (${trimmed})` : `() => (${trimmed})`;
}

export function parseCliArgs(argv: string[]): ParsedCli {
  const globalValues = new Map<string, string>();
  const globalFlags = new Set<string>();
  const cmdValues = new Map<string, string>();
  const cmdFlags = new Set<string>();
  const positionals: string[] = [];
  let command = '';
  let afterDoubleDash = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (!afterDoubleDash && arg === '--') {
      afterDoubleDash = true;
      continue;
    }
    if (!afterDoubleDash) {
      if (arg === '-h') { globalFlags.add('help'); continue; }
      if (arg === '-i') { cmdFlags.add('interactive'); continue; }
      if (arg === '-s') {
        const val = argv[++i];
        if (val === undefined) throw new Error('-s/--session needs a value');
        globalValues.set('session', val);
        continue;
      }
      const m = /^--([a-z-]+)(?:=(.*))?$/s.exec(arg);
      if (m) {
        const [, name, inline] = m;
        if (GLOBAL_BOOL_FLAGS.has(name)) {
          if (inline !== undefined) throw new Error(`--${name} takes no value`);
          globalFlags.add(name);
          continue;
        }
        if (GLOBAL_VALUE_FLAGS.has(name)) {
          const val = inline ?? argv[++i];
          if (val === undefined) throw new Error(`--${name} needs a value`);
          globalValues.set(name, val);
          continue;
        }
        if (CMD_BOOL_FLAGS.has(name)) {
          if (inline !== undefined) throw new Error(`--${name} takes no value`);
          cmdFlags.add(name);
          continue;
        }
        if (CMD_VALUE_FLAGS.has(name)) {
          const val = inline ?? argv[++i];
          if (val === undefined) throw new Error(`--${name} needs a value`);
          cmdValues.set(name, val);
          continue;
        }
        throw new Error(`unknown option --${name} (run \`pyro open --help\`)`);
      }
    }
    if (!command) command = arg;
    else positionals.push(arg);
  }
  return { command, positionals, globalValues, globalFlags, cmdValues, cmdFlags };
}

function buildBrowserOptions(p: ParsedCli): { options: BrowserToolsOptions; idleTimeoutMs?: number } {
  const options: BrowserToolsOptions = {};
  const v = p.globalValues;
  if (v.has('ws')) options.wsEndpoint = v.get('ws');
  if (p.globalFlags.has('fork')) options.fork = true;
  if (p.globalFlags.has('isolated')) options.isolated = true;
  if (p.globalFlags.has('no-snapshot')) options.snapshotAfterAction = false;
  if (v.has('viewport')) {
    const raw = v.get('viewport')!;
    const m = /^(\d+)x(\d+)$/.exec(raw);
    if (!m) throw new Error(`--viewport expects <w>x<h>, got ${JSON.stringify(raw)}`);
    options.viewport = { width: Number(m[1]), height: Number(m[2]) };
  }
  if (v.has('device-scale-factor')) {
    const n = Number(v.get('device-scale-factor'));
    if (!Number.isFinite(n) || n < 0.5 || n > 8) throw new Error('--device-scale-factor must be between 0.5 and 8');
    options.deviceScaleFactor = n;
  }
  if (v.has('user-agent')) options.userAgent = v.get('user-agent');
  if (v.has('proxy')) options.proxy = v.get('proxy');
  if (v.has('timeout-action')) options.actionTimeout = Number(v.get('timeout-action'));
  if (v.has('timeout-navigation')) options.navigationTimeout = Number(v.get('timeout-navigation'));
  if (v.has('profile-dir')) options.profileDir = v.get('profile-dir');
  if (v.has('profile')) options.profile = v.get('profile');
  if (v.has('allowed-origins')) options.allowedOrigins = originList(v.get('allowed-origins')!);
  if (v.has('blocked-origins')) options.blockedOrigins = originList(v.get('blocked-origins')!);
  if (v.has('output-dir')) options.outputDir = path.resolve(v.get('output-dir')!);
  let idleTimeoutMs: number | undefined;
  if (v.has('idle-timeout')) {
    const sec = Number(v.get('idle-timeout'));
    if (!Number.isFinite(sec) || sec < 0) throw new Error('--idle-timeout must be >= 0 seconds');
    idleTimeoutMs = sec * 1000;
  }
  return { options, idleTimeoutMs };
}

function outputJson(obj: unknown): void {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function copyOutputArtifact(record: SessionRecord, result: ToolResult, requestedPath?: string): string | undefined {
  if (!requestedPath) return undefined;
  const structured = result.structuredContent as { path?: string } | undefined;
  let srcPath = structured?.path;
  if (!srcPath) {
    for (const block of result.content) {
      if (block.type === 'resource_link' && block.uri.startsWith('file://')) {
        srcPath = decodeURIComponent(new URL(block.uri).pathname);
        break;
      }
    }
  }
  if (!srcPath) {
    const candidate = path.join(record.outputDir, path.basename(requestedPath));
    if (fs.existsSync(candidate)) srcPath = candidate;
  }
  if (!srcPath || !fs.existsSync(srcPath)) return undefined;
  const dest = path.resolve(requestedPath);
  if (path.resolve(srcPath) !== dest) {
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    fs.copyFileSync(srcPath, dest);
  }
  return dest;
}

async function runSessions(asJson: boolean): Promise<number> {
  const names = listSessionNames();
  const active: { session: string; pid: number; startedAt: string; tabs: number; url?: string }[] = [];
  for (const name of names) {
    const rec = readSession(name);
    if (!rec) continue;
    try {
      const res = await sendRequest(rec, { type: 'status' }, 2000);
      if (res.ok && res.status) {
        const cur = res.status.tabs.find((t) => t.current) ?? res.status.tabs[0];
        active.push({
          session: res.status.session,
          pid: res.status.pid,
          startedAt: res.status.startedAt,
          tabs: res.status.tabs.length,
          url: cur?.url,
        });
        continue;
      }
    } catch {
      // Stale session file.
    }
    removeSessionFile(name, rec.pid);
  }
  if (asJson) {
    outputJson({ ok: true, sessions: active });
  } else if (!active.length) {
    process.stdout.write('No active sessions.\n');
  } else {
    for (const s of active) {
      process.stdout.write(`${s.session}\tpid=${s.pid}\ttabs=${s.tabs}\t${s.url ?? '(no page)'}\n`);
    }
  }
  return 0;
}

async function runClose(name: string, all: boolean, asJson: boolean): Promise<number> {
  const targets = all ? listSessionNames() : [name];
  const closed: string[] = [];
  for (const t of targets) {
    const rec = readSession(t);
    if (!rec) continue;
    if (await isAlive(rec)) {
      try { await sendRequest(rec, { type: 'close' }, 5000); } catch { /* closing */ }
      closed.push(t);
    }
    removeSessionFile(t, rec.pid);
  }
  if (asJson) {
    outputJson({ ok: true, closed });
  } else if (closed.length) {
    process.stdout.write(`Closed session(s): ${closed.join(', ')}\n`);
  } else {
    process.stdout.write(`Session ${name} is not running.\n`);
  }
  return 0;
}

function mapCommandToTool(p: ParsedCli): { tool: string; input: Record<string, unknown>; outPath?: string; interactive?: boolean; extractField?: 'url' | 'title' } {
  const pos = p.positionals;
  const cmd = p.command;
  const need = (idx: number, label: string): string => {
    const val = pos[idx];
    if (val === undefined) throw new Error(`${cmd}: missing ${label}`);
    return val;
  };

  switch (cmd) {
    case 'open':
    case 'goto': {
      let url = need(0, '<url>');
      if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(url)) url = `https://${url}`;
      return { tool: 'browser_navigate', input: { url } };
    }
    case 'back':
      return { tool: 'browser_navigate_back', input: {} };
    case 'snapshot':
      return { tool: 'browser_snapshot', input: {}, interactive: p.cmdFlags.has('interactive') };
    case 'click': {
      const ref = normalizeRef(need(0, '<ref>'));
      const input: Record<string, unknown> = { element: ref, ref };
      if (p.cmdFlags.has('double')) input.doubleClick = true;
      if (p.cmdValues.has('button')) input.button = p.cmdValues.get('button');
      return { tool: 'browser_click', input };
    }
    case 'dblclick': {
      const ref = normalizeRef(need(0, '<ref>'));
      return { tool: 'browser_click', input: { element: ref, ref, doubleClick: true } };
    }
    case 'fill':
    case 'type': {
      const ref = normalizeRef(need(0, '<ref>'));
      const text = pos.slice(1).join(' ');
      if (pos.length < 2) throw new Error(`${cmd}: missing <text>`);
      const input: Record<string, unknown> = { element: ref, ref, text };
      if (p.cmdFlags.has('submit')) input.submit = true;
      if (p.cmdFlags.has('slowly')) input.slowly = true;
      return { tool: 'browser_type', input };
    }
    case 'press':
      return { tool: 'browser_press_key', input: { key: need(0, '<key>') } };
    case 'select': {
      const ref = normalizeRef(need(0, '<ref>'));
      const values = pos.slice(1);
      if (!values.length) throw new Error('select: missing <value...>');
      return { tool: 'browser_select_option', input: { element: ref, ref, values } };
    }
    case 'hover': {
      const ref = normalizeRef(need(0, '<ref>'));
      return { tool: 'browser_hover', input: { element: ref, ref } };
    }
    case 'drag': {
      const startRef = normalizeRef(need(0, '<fromRef>'));
      const endRef = normalizeRef(need(1, '<toRef>'));
      return { tool: 'browser_drag', input: { startElement: startRef, startRef, endElement: endRef, endRef } };
    }
    case 'wait': {
      if (p.cmdValues.has('text')) return { tool: 'browser_wait_for', input: { text: p.cmdValues.get('text') } };
      if (p.cmdValues.has('text-gone')) return { tool: 'browser_wait_for', input: { textGone: p.cmdValues.get('text-gone') } };
      const raw = need(0, '<ms> or --text <str>');
      const ms = Number(raw);
      if (!Number.isFinite(ms) || ms < 0) throw new Error(`wait: expected milliseconds, got ${JSON.stringify(raw)}`);
      return { tool: 'browser_wait_for', input: { time: Math.min(60, ms / 1000) } };
    }
    case 'get': {
      const sub = need(0, 'text | url | title | box');
      if (sub === 'text') {
        const input: Record<string, unknown> = {};
        if (pos[1]) {
          const ref = normalizeRef(pos[1]);
          input.element = ref;
          input.ref = ref;
        }
        return { tool: 'browser_get_text', input };
      }
      if (sub === 'url' || sub === 'title') {
        return { tool: 'browser_evaluate', input: { function: sub === 'url' ? '() => location.href' : '() => document.title' }, extractField: sub };
      }
      if (sub === 'box') {
        const refs = pos.slice(1).map(normalizeRef);
        if (!refs.length) throw new Error('get box: missing <ref...>');
        return { tool: 'browser_get_bounding_box', input: { elements: refs.map((ref) => ({ element: ref, ref })) } };
      }
      throw new Error(`get: unknown property ${JSON.stringify(sub)} (expected text, url, title, box)`);
    }
    case 'screenshot': {
      const outPath = p.cmdValues.get('out') ?? pos[0];
      const ext = outPath ? path.extname(outPath).toLowerCase() : '';
      const type = p.cmdFlags.has('jpeg') || ext === '.jpg' || ext === '.jpeg' ? 'jpeg' : 'png';
      const filename = outPath ? path.basename(outPath) : `screenshot-${Date.now()}.${type === 'jpeg' ? 'jpg' : 'png'}`;
      const input: Record<string, unknown> = { type, filename, includeImage: false };
      if (p.cmdFlags.has('full') || p.cmdFlags.has('full-page')) input.fullPage = true;
      if (p.cmdValues.has('ref')) {
        const ref = normalizeRef(p.cmdValues.get('ref')!);
        input.element = ref;
        input.ref = ref;
      }
      return { tool: 'browser_take_screenshot', input, outPath };
    }
    case 'pdf': {
      const outPath = p.cmdValues.get('out') ?? pos[0];
      const filename = outPath ? path.basename(outPath) : `page-${Date.now()}.pdf`;
      return { tool: 'browser_pdf_save', input: { filename }, outPath };
    }
    case 'tab': {
      const sub = pos[0] ?? 'list';
      if (sub === 'list') return { tool: 'browser_tabs', input: { action: 'list' } };
      if (sub === 'new') {
        const input: Record<string, unknown> = { action: 'new' };
        if (pos[1]) input.url = pos[1];
        return { tool: 'browser_tabs', input };
      }
      if (sub === 'close') {
        const input: Record<string, unknown> = { action: 'close' };
        if (pos[1] !== undefined) input.index = Number(pos[1]);
        return { tool: 'browser_tabs', input };
      }
      const idx = Number(sub);
      if (Number.isInteger(idx) && idx >= 0) {
        return { tool: 'browser_tabs', input: { action: 'select', index: idx } };
      }
      throw new Error(`tab: unknown subcommand ${JSON.stringify(sub)} (expected list, new, close, or <index>)`);
    }
    case 'dialog': {
      const action = need(0, 'accept | dismiss');
      if (action !== 'accept' && action !== 'dismiss') throw new Error(`dialog: expected accept or dismiss, got ${JSON.stringify(action)}`);
      const input: Record<string, unknown> = { accept: action === 'accept' };
      if (pos[1] !== undefined) input.promptText = pos.slice(1).join(' ');
      return { tool: 'browser_handle_dialog', input };
    }
    case 'upload': {
      const paths = pos.map((f) => path.resolve(f));
      return { tool: 'browser_file_upload', input: { paths } };
    }
    case 'resize': {
      const width = Number(need(0, '<width>'));
      const height = Number(need(1, '<height>'));
      const input: Record<string, unknown> = { width, height };
      if (p.cmdValues.has('dpr')) input.deviceScaleFactor = Number(p.cmdValues.get('dpr'));
      return { tool: 'browser_resize', input };
    }
    case 'console':
      return { tool: 'browser_console_messages', input: { onlyErrors: p.cmdFlags.has('errors') } };
    case 'network':
      return { tool: 'browser_network_requests', input: { includeStatic: p.cmdFlags.has('static') } };
    case 'js': {
      const expr = pos.join(' ');
      if (!expr.trim()) throw new Error('js: missing <expression>');
      const rawRef = p.cmdValues.get('ref');
      const input: Record<string, unknown> = { function: wrapJsExpression(expr, !!rawRef) };
      if (rawRef) {
        const ref = normalizeRef(rawRef);
        input.element = ref;
        input.ref = ref;
      }
      return { tool: 'browser_evaluate', input };
    }
    default:
      throw new Error(`unknown command ${JSON.stringify(cmd)}`);
  }
}

export async function main(argv: string[]): Promise<number> {
  let parsed: ParsedCli;
  try {
    parsed = parseCliArgs(argv);
  } catch (e) {
    process.stderr.write(`pyro: ${e instanceof Error ? e.message : e}\n`);
    return 2;
  }

  if (parsed.globalFlags.has('help') || !parsed.command) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }

  const asJson = parsed.globalFlags.has('json');
  let name: string;
  try {
    name = sessionName(parsed.globalValues.get('session'));
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (asJson) outputJson({ ok: false, error: msg });
    else process.stderr.write(`pyro: ${msg}\n`);
    return 2;
  }

  if (parsed.command === 'sessions') return runSessions(asJson);
  if (parsed.command === 'close') return runClose(name, parsed.cmdFlags.has('all'), asJson);

  let mapped: ReturnType<typeof mapCommandToTool>;
  let built: ReturnType<typeof buildBrowserOptions>;
  try {
    mapped = mapCommandToTool(parsed);
    built = buildBrowserOptions(parsed);
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (asJson) outputJson({ ok: false, error: msg });
    else process.stderr.write(`pyro: ${msg}\n`);
    return 2;
  }

  try {
    const record = await ensureDaemon(name, built.options, built.idleTimeoutMs);
    const resp = await sendRequest(record, { type: 'tool', name: mapped.tool, input: mapped.input });
    if (!resp.ok || !resp.result) {
      const msg = resp.ok ? 'empty response from daemon' : resp.error;
      if (asJson) outputJson({ ok: false, error: msg });
      else process.stderr.write(`pyro: ${msg}\n`);
      return 1;
    }
    const result = resp.result;
    let text = toolResultText(result);
    if (mapped.interactive && !result.isError) {
      text = filterInteractiveSnapshot(text);
    }
    const copiedPath = !result.isError ? copyOutputArtifact(record, result, mapped.outPath) : undefined;
    if (mapped.extractField && !result.isError) {
      // `browser_evaluate` returns JSON in the result text; extract the plain string for `get url` / `get title`.
      const m = /```json\n([\s\S]*?)\n```/.exec(text);
      if (m) {
        try {
          const val = JSON.parse(m[1]);
          if (typeof val === 'string') text = val;
        } catch { /* keep raw */ }
      }
    }
    if (asJson) {
      outputJson({
        ok: !result.isError,
        isError: !!result.isError,
        text,
        ...(copiedPath ? { path: copiedPath } : {}),
        ...(result.structuredContent ? { data: result.structuredContent } : {}),
      });
    } else if (copiedPath) {
      process.stdout.write(`${copiedPath}\n`);
    } else {
      const stream = result.isError ? process.stderr : process.stdout;
      stream.write(text.endsWith('\n') ? text : `${text}\n`);
    }
    return result.isError ? 1 : 0;
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (asJson) outputJson({ ok: false, error: msg });
    else process.stderr.write(`pyro: ${msg}\n`);
    return 1;
  }
}
