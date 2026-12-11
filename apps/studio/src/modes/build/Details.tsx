/**
 * The preview's lower pane: Changes (unsaved and saved, with their diff), Terminal (a log built
 * from the model, and a few commands answered from it) and Files (the repo as this branch has it).
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import { File, FileDiff as FileDiffIcon, Folder, GitCommitHorizontal, ListTree, PencilLine, X } from 'lucide-react';
import { relatedPlans } from '@/model/actions';
import { branchCommits, chain, specAt, unpushedCommits, workspaceChanges } from '@/model/git';
import type { Commit, FileDiff, Project, RunId, TestRun, Thread, Workspace } from '@/model/types';
import { overlaps, runsFor } from '@/model/workspace';
import { shell } from '@/shell/api';
import { useHere } from '@/shell/here';
import { setParams } from '@/shell/router';
import { fileDiffs, fileText, repoFiles } from '@/sim/files';
import { useThread } from '@/store';
import * as actions from '@/store/actions';
import { Button, CodeBlock, DiffView, IconButton, Switch, Tabs, Tree, cn } from '@/ui';
import type { TreeNode } from '@/ui';
import { agentLabel, authorLabel, diffSummary, diffsOfCommit, plural, stamp } from './lib';
import type { DetailsTab } from './lib';
import { commitKey } from './chat/timeline';

// ───────────────────────────── changes ─────────────────────────────

function Changes() {
  const here = useHere();
  const { project, ctx, wsId, me } = here;
  const ws = ctx.workspace;
  const local = runsFor(ws, me) === 'local';
  const isBase = ws.kind === 'base';
  const commits = useMemo(() => (isBase ? chain(project, project.branches[ws.branch]!.head).reverse().slice(0, 20) : [...branchCommits(project, ws.branch)].reverse()), [project, ws.branch, isBase]);
  const unsaved = local && !isBase ? ws.working : [];
  const [picked, setPicked] = useState<string | null>(null);
  useEffect(() => setPicked(null), [wsId]);
  const selected = picked && (picked === 'unsaved' ? unsaved.length > 0 : commits.some((c) => c.id === picked)) ? picked : unsaved.length ? 'unsaved' : commits[0]?.id;
  const commit = commits.find((c) => c.id === selected);
  const files = useMemo(() => (selected === 'unsaved' ? fileDiffs(unsaved, specAt(project, project.branches[ws.branch]!.head)) : commit ? diffsOfCommit(project, commit) : []), [selected, unsaved, commit, project, ws.branch]);
  // Other open work that changes the same files, file by file.
  const overlap = useMemo(() => {
    const byFile = new Map<string, string[]>();
    for (const o of isBase ? [] : overlaps(project, wsId)) for (const f of o.files) byFile.set(f, [...(byFile.get(f) ?? []), project.workspaces[o.workspace]?.ticket ?? o.workspace]);
    return [...byFile.entries()];
  }, [project, wsId, isBase]);
  const row = (id: string, title: string, meta: string, icon: typeof File) => {
    const Icon = icon;
    return (
      <button key={id} type="button" aria-current={selected === id ? 'true' : undefined} onClick={() => setPicked(id)} className={cn('flex w-full items-start gap-2 rounded-sm px-2 py-1.5 text-left focus-ring-inset', selected === id ? 'bg-blue-soft' : 'hover:bg-hover')}>
        <Icon className={cn('mt-0.5 size-3.5 shrink-0', selected === id ? 'text-blue-ink' : 'text-muted')} aria-hidden />
        <span className="flex min-w-0 flex-1 flex-col">
          {/* A commit's title is what tells the commits apart: it wraps instead of losing its end. */}
          <span className="line-clamp-3 break-words text-sm leading-[18px] text-ink" title={title}>{title}</span>
          <span className="break-words text-2xs text-muted">{meta}</span>
        </span>
      </button>
    );
  };
  return (
    <div className="flex min-h-0 flex-1">
      <div className="flex w-[232px] shrink-0 flex-col border-r border-line">
        <div className="min-h-0 flex-1 overflow-y-auto p-1.5 scroll-thin">
          {unsaved.length > 0 && row('unsaved', `${plural(unsaved.length, 'unsaved change')}`, [...new Set(unsaved.map((c) => authorLabel(project, c.by, me)))].join(', ').replace(/^You$/, 'by you'), PencilLine)}
          {commits.map((c) => row(c.id, c.message.split('\n')[0]!, `${c.id} · ${authorLabel(project, c.author, me)} · ${stamp(c.at)}`, GitCommitHorizontal))}
          {!unsaved.length && !commits.length && <p className="px-2 py-4 text-xs text-muted">Nothing is changed on this branch yet.</p>}
        </div>
        {!isBase && (
          <div className="shrink-0 border-t border-line p-1.5">
            <Button size="sm" block icon={ListTree} onClick={() => shell.openChanges(here)}>Open all changes</Button>
          </div>
        )}
      </div>
      <div className="min-h-0 min-w-0 flex-1 overflow-y-auto p-2 scroll-thin">
        {overlap.map(([file, who]) => (
          <p key={file} className="mb-1.5 px-1 text-xs text-warn-ink">{who.join(' and ')} also {who.length === 1 ? 'changes' : 'change'} <span className="font-mono">{file.split('/').pop()}</span>.</p>
        ))}
        {selected === 'unsaved' && (
          <ul className="mb-2 flex flex-col gap-0.5 text-xs text-muted">
            {unsaved.map((c) => <li key={c.id} className="truncate"><span className="text-ink">{c.title}</span> · {authorLabel(project, c.by, me)}</li>)}
          </ul>
        )}
        {files.length ? <DiffView key={selected} files={files} defaultOpen={files.length > 3 ? 1 : 'all'} /> : <p className="px-1 py-3 text-xs text-muted">{selected ? 'This one changes no file lines.' : 'Pick a change to see its files.'}</p>}
      </div>
    </div>
  );
}

// ───────────────────────────── terminal ─────────────────────────────

type Line = { tone: 'cmd' | 'out' | 'dim' | 'ok' | 'bad'; text: string };
const KNOWN = ['git status', 'git log --oneline', 'git diff --stat', 'bun test'];
const line = (tone: Line['tone'], text: string): Line => ({ tone, text });

function runLines(p: Project, run: TestRun): Line[] {
  const spec = specAt(p, run.commit);
  const out = run.results.map((r) => line(r.status === 'pass' ? 'ok' : 'bad', `  ${r.status === 'pass' ? 'pass' : 'FAIL'}  ${spec.tests[r.plan]?.title ?? r.plan}${run.viewports.length > 1 ? ` (${r.viewport})` : ''}`));
  if (run.status === 'running') out.push(line('dim', `  running, ${run.queue?.length ?? 0} to go`));
  else {
    const failed = run.results.filter((r) => r.status === 'fail').length;
    out.push(line(failed ? 'bad' : 'ok', `  ${run.results.length - failed} passed, ${failed} failed on ${run.branch} at ${run.commit}`));
  }
  return out;
}

/** The log of a workspace, from what is known: how it was created, its dev server, the agent's tool lines, commits and test runs. */
function modelLog(p: Project, ws: Workspace, thread: Thread | undefined, local: boolean, skipRuns: Set<RunId>): Line[] {
  const b = p.branches[ws.branch]!;
  const out: Line[] = [];
  const base = p.baseBranch;
  if (ws.kind === 'base') out.push(line('dim', `# ${base} at ${b.head}, read-only`));
  else {
    const first = branchCommits(p, ws.branch)[0];
    out.push(line('dim', `# Workspace created from ${base} at ${first?.parent ?? b.forkPoint}`));
    if (local && ws.worktree) out.push(line('cmd', `git worktree add ${ws.worktree} ${ws.branch}`));
  }
  if (!local) {
    out.push(line('dim', `# No worktree on this machine: ${ws.cloud ? 'a cloud agent works on this branch' : 'this is a teammate\'s branch as GitHub has it'}. Open locally to get a terminal.`));
  } else if (ws.status === 'active' && ws.devPort) {
    out.push(line('cmd', 'bun run dev'), line('out', `  VITE ready, serving http://localhost:${ws.devPort}/`));
  } else if (ws.status === 'parked') out.push(line('dim', '# Parked: the dev server is stopped.'));

  const events: { at: number; lines: Line[] }[] = [];
  const covered = new Set<string>();
  const shownRuns = new Set<RunId>(skipRuns);
  for (const m of thread?.messages ?? []) {
    if (m.kind === 'work') {
      const c = m.commit ? p.commits[m.commit] : undefined;
      if (c) covered.add(commitKey(c));
      const now = c ? (branchCommits(p, ws.branch).find((x) => commitKey(x) === commitKey(c)) ?? c) : undefined;
      events.push({
        at: m.at,
        lines: [
          line('dim', `# ${agentLabel(thread!.agent)}: ${m.title}`),
          ...m.raw.map((r) => line('out', `  ${r.tool.padEnd(5)} ${r.text}${r.detail ? `  ${r.detail}` : ''}`)),
          ...(m.status === 'running' ? [line('dim', `  ${m.steps.find((s) => s.status === 'running')?.text ?? 'working'} ...`)] : []),
          ...(now ? [line('out', `[${ws.branch} ${now.id}] ${now.message.split('\n')[0]}`)] : []),
        ],
      });
    } else if (m.kind === 'tests' && p.runs[m.run]) {
      shownRuns.add(m.run);
      events.push({ at: m.at, lines: [line('cmd', 'bun test:e2e --related'), ...runLines(p, p.runs[m.run]!)] });
    }
  }
  for (const c of ws.kind === 'base' ? [] : branchCommits(p, ws.branch)) {
    if (!covered.has(commitKey(c))) events.push({ at: c.at, lines: [line('out', `[${ws.branch} ${c.id}] ${c.message.split('\n')[0]}`)] });
  }
  for (const r of Object.values(p.runs)) {
    if (r.workspace === ws.id && !shownRuns.has(r.id)) events.push({ at: r.startedAt, lines: [line('cmd', `bun test:e2e${r.by.kind === 'ci' ? '  # CI' : ''}`), ...runLines(p, r)] });
  }
  events.sort((a, b2) => a.at - b2.at);
  return [...out, ...events.flatMap((e) => e.lines)];
}

function answer(p: Project, ws: Workspace, command: string, local: boolean): Line[] {
  const b = p.branches[ws.branch]!;
  const commits = branchCommits(p, ws.branch);
  if (command === 'git status') {
    const ahead = unpushedCommits(p, ws.branch).length;
    const out = [line('out', `On branch ${ws.branch}`)];
    out.push(line('out', b.remoteHead === null ? 'This branch is not on GitHub yet.' : ahead ? `Your branch is ahead of 'origin/${ws.branch}' by ${plural(ahead, 'commit')}.` : `Your branch is up to date with 'origin/${ws.branch}'.`));
    const files = local ? fileDiffs(ws.working, specAt(p, b.head)) : [];
    if (files.length) out.push(line('out', 'Changes not saved:'), ...files.map((f) => line('bad', `        ${f.isNew ? 'new file:   ' : f.isDeleted ? 'deleted:    ' : 'modified:   '}${f.file}`)));
    else out.push(line('out', 'nothing to commit, working tree clean'));
    return out;
  }
  if (command === 'git log --oneline') {
    const mine = [...commits].reverse().map((c) => line('out', `${c.id} ${c.message.split('\n')[0]}`));
    const fork = ws.kind === 'base' ? chain(p, b.head).reverse().slice(0, 8) : chain(p, b.forkPoint).reverse().slice(0, 3);
    return [...mine, ...fork.map((c, i) => line('dim', `${c.id} ${i === 0 && ws.kind !== 'base' ? `(${p.baseBranch}) ` : ''}${c.message.split('\n')[0]}`))];
  }
  if (command === 'git diff --stat') {
    const unsaved = local ? fileDiffs(ws.working, specAt(p, b.head)) : [];
    const files = unsaved.length ? unsaved : fileDiffs(workspaceChanges(p, ws), specAt(p, b.forkPoint));
    if (!files.length) return [line('out', 'No changes.')];
    const width = Math.max(...files.map((f) => f.file.length));
    return [
      ...(unsaved.length ? [] : [line('dim', `# nothing unsaved; this branch against ${p.baseBranch}:`)]),
      ...files.map((f) => line('out', ` ${f.file.padEnd(width)} | +${f.added} -${f.removed}`)),
      line('out', ` ${diffSummary(files).replace('−', '-')}`),
    ];
  }
  return [line('dim', `This prototype's terminal knows: ${KNOWN.join(', ')}.`)];
}

const TONE: Record<Line['tone'], string> = { cmd: 'text-ink', out: 'text-muted', dim: 'text-faint', ok: 'text-ok-ink', bad: 'text-bad-ink' };

function Terminal() {
  const { projectId, project, ctx, wsId, me } = useHere();
  const ws = ctx.workspace;
  const thread = useThread(projectId, wsId);
  const local = runsFor(ws, me) === 'local';
  const [session, setSession] = useState<{ ws: string; items: { command: string; lines: Line[]; run?: RunId }[] }>({ ws: wsId, items: [] });
  const items = session.ws === wsId ? session.items : [];
  const [text, setText] = useState('');
  const mine = useMemo(() => new Set(items.flatMap((i) => (i.run ? [i.run] : []))), [items]);
  const log = useMemo(() => modelLog(project, ws, thread, local, mine), [project, ws, thread, local, mine]);
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => end.current?.scrollIntoView({ block: 'end' }), [log.length, items.length]);

  const submit = () => {
    const command = text.trim().replace(/\s+/g, ' ');
    if (!command) return;
    setText('');
    if (command === 'clear') return setSession({ ws: wsId, items: [] });
    let entry: { command: string; lines: Line[]; run?: RunId };
    if (command === 'bun test') {
      const n = relatedPlans(project, wsId, me).length;
      const run = n ? actions.runTests(projectId, wsId, { plans: 'related' }) : undefined;
      entry = { command, lines: [line('dim', run ? `# running ${plural(n, 'related test')}` : '# no test visits the screens this branch changes')], run };
    } else entry = { command, lines: answer(project, ws, command === 'help' ? '' : command, local) };
    setSession({ ws: wsId, items: [...items, entry] });
  };
  return (
    <div className="flex min-h-0 flex-1 flex-col bg-panel-2 font-mono text-xs leading-[18px]">
      <div className="min-h-0 flex-1 overflow-auto px-3 py-2 scroll-thin" role="log" aria-label="Terminal output">
        {log.map((l, i) => <div key={i} className={cn('whitespace-pre', TONE[l.tone])}>{l.tone === 'cmd' ? <><span className="text-faint">$ </span>{l.text}</> : l.text}</div>)}
        {items.map((it, i) => (
          <div key={`s${i}`}>
            <div className="whitespace-pre text-ink"><span className="text-faint">$ </span>{it.command}</div>
            {it.lines.map((l, k) => <div key={k} className={cn('whitespace-pre', TONE[l.tone])}>{l.text}</div>)}
            {it.run && project.runs[it.run] && runLines(project, project.runs[it.run]!).map((l, k) => <div key={`r${k}`} className={cn('whitespace-pre', TONE[l.tone])}>{l.text}</div>)}
          </div>
        ))}
        <div ref={end} />
      </div>
      <label className="flex h-8 shrink-0 items-center gap-2 border-t border-line bg-panel px-3">
        <span className="text-faint">$</span>
        <input aria-label="Terminal command" value={text} disabled={!local} onChange={(e) => setText(e.target.value)} onKeyDown={(e) => { if (e.key === 'Enter') submit(); }} placeholder={local ? 'git status, git log --oneline, git diff --stat, bun test' : 'No worktree on this machine'} spellCheck={false} autoComplete="off" className="h-full min-w-0 flex-1 bg-transparent font-mono text-xs text-ink outline-none placeholder:text-faint" />
      </label>
    </div>
  );
}

// ───────────────────────────── files ─────────────────────────────

function treeOf(files: string[], changed: Map<string, FileDiff>): TreeNode[] {
  interface Dir { dirs: Map<string, Dir>; files: string[] }
  const root: Dir = { dirs: new Map(), files: [] };
  for (const f of files) {
    const parts = f.split('/');
    let d = root;
    for (const part of parts.slice(0, -1)) {
      if (!d.dirs.has(part)) d.dirs.set(part, { dirs: new Map(), files: [] });
      d = d.dirs.get(part)!;
    }
    d.files.push(f);
  }
  const build = (d: Dir, prefix: string): TreeNode[] => [
    ...[...d.dirs.entries()].sort(([a], [b]) => (a < b ? -1 : 1)).map(([first, dir]): TreeNode => {
      // A folder that only holds one folder is shown with it on one row: apps/fe/src.
      let name = first;
      let sub = dir;
      while (sub.dirs.size === 1 && !sub.files.length) {
        const [next, inner] = [...sub.dirs.entries()][0]!;
        name = `${name}/${next}`;
        sub = inner;
      }
      const id = `${prefix}${name}/`;
      const touched = [...changed.keys()].some((f) => f.startsWith(id));
      return { id, label: name, icon: Folder, children: build(sub, id), trailing: touched ? <span className="size-1.5 rounded-full bg-accent" role="img" aria-label="Has changed files" /> : undefined };
    }),
    ...d.files.sort().map((f): TreeNode => {
      const diff = changed.get(f);
      return { id: f, label: f.split('/').pop()!, icon: File, trailing: diff ? <span className={cn('font-mono text-2xs tnum', diff.isNew ? 'text-ok-ink' : 'text-accent-ink')}>{diff.isNew ? 'new' : `+${diff.added} -${diff.removed}`}</span> : undefined };
    }),
  ];
  return build(root, '');
}
const folderIds = (nodes: TreeNode[]): string[] => nodes.flatMap((n) => (n.children ? [n.id, ...folderIds(n.children)] : []));
/** The folders to open so that these files can be seen. */
const foldersOf = (nodes: TreeNode[], files: string[]): string[] => folderIds(nodes).filter((id) => files.some((f) => f.startsWith(id)));

function Files() {
  const { project, ctx, route, wsId } = useHere();
  const ws = ctx.workspace;
  const files = useMemo(() => repoFiles(ctx.spec), [ctx.spec]);
  const changed = useMemo(() => new Map((ws.kind === 'base' ? [] : fileDiffs(workspaceChanges(project, ws), ctx.now)).map((d) => [d.file, d] as const)), [project, ws, ctx.now]);
  const nodes = useMemo(() => treeOf(files, changed), [files, changed]);
  const file = route.params.file && files.includes(route.params.file) ? route.params.file : undefined;
  const [onlyChanges, setOnlyChanges] = useState(false);
  const initial = useMemo(() => foldersOf(nodes, [...[...changed.keys()].filter((f) => !f.startsWith('.pyro-studio/')), ...(file ? [file] : [])]), [wsId]);
  const [expanded, setExpanded] = useState(initial);
  useEffect(() => setExpanded(initial), [initial]);
  useEffect(() => {
    if (file) setExpanded((e) => [...new Set([...e, ...foldersOf(nodes, [file])])]);
  }, [file]);
  const diff = file ? changed.get(file) : undefined;
  const text = file ? fileText(ctx.spec, file) : [];
  const marks = diff ? diff.hunks.flatMap((h) => h.add.map((_, i) => h.line + i)) : [];
  return (
    <div className="flex min-h-0 flex-1">
      <div className="w-[232px] shrink-0 overflow-y-auto border-r border-line p-1.5 scroll-thin">
        <Tree aria-label="Files" indent={10} nodes={nodes} selected={file ?? null} expanded={expanded} onExpandedChange={setExpanded} onSelect={(id, node) => { if (!node.children) setParams({ file: id, details: 'files' }); }} />
      </div>
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {file ? (
          <>
            <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-2.5">
              <span className="min-w-0 flex-1 truncate font-mono text-xs text-ink" title={file}>{file}</span>
              {diff ? <Switch checked={onlyChanges} onChange={setOnlyChanges} label="Changes only" /> : <span className="text-2xs text-faint">not changed on this branch</span>}
            </div>
            <div className="min-h-0 flex-1 overflow-auto p-2 scroll-thin">
              {diff && onlyChanges ? <DiffView files={[diff]} /> : <CodeBlock code={text.join('\n')} lineNumbers highlight={marks} />}
            </div>
          </>
        ) : (
          <div className="flex flex-1 flex-col items-center justify-center gap-1 px-4 text-center text-xs text-muted">
            <FileDiffIcon className="size-4 text-faint" aria-hidden />
            <p>Pick a file to read it as this branch has it.</p>
            {changed.size > 0 && <p className="text-faint">{plural(changed.size, 'file')} changed on this branch are marked.</p>}
          </div>
        )}
      </div>
    </div>
  );
}

// ───────────────────────────── the pane ─────────────────────────────

export function Details({ tab }: { tab: DetailsTab }) {
  return (
    <section aria-label="Details" className="flex min-h-0 min-w-0 flex-1 flex-col bg-panel">
      <div className="flex h-9 shrink-0 items-end border-b border-line pl-3 pr-1.5">
        <Tabs size="sm" aria-label="Details" value={tab} onChange={(v: DetailsTab) => setParams({ details: v })} items={[{ value: 'changes', label: 'Changes' }, { value: 'terminal', label: 'Terminal' }, { value: 'files', label: 'Files' }]} className="flex-1 border-b-0" />
        <IconButton label="Close details" icon={X} variant="ghost" size="sm" className="mb-1.5" onClick={() => setParams({ details: undefined })} />
      </div>
      {tab === 'changes' ? <Changes /> : tab === 'terminal' ? <Terminal /> : <Files />}
    </section>
  );
}
