/**
 * The repo as files. The demo app is data (AppSpec); people need to see files and diffs.
 * Every file's text is a pure function of the spec, so a diff always agrees with what the
 * canvas shows: the same spec gives the same lines, and a line changes only when the spec does.
 *
 * Hunks hold changed lines only. `Hunk.line` is the 1-based line in the new text where the hunk
 * starts (for a pure deletion: the line that now follows the removed ones).
 */
import { applyChanges, setAt } from '@/model/spec';
import type { AppSpec, Change, ChangeLayer, FileDiff, FileEdit, Json, NodeId, Path, TestPlan } from '@/model/types';
import { DB_FILE, PAGE_FILE, PLAN_FILE, STATE_FILE, TEST_FILE, TOKEN_FILE, DEMO_FILE } from '@/sim/world/base';
import { apiFile, databaseFile, defineFile, FIXED_FILES, jsonFile, testFile, themeFile } from './files/code';
import { composeEdits, diffLines } from './files/diff';
import { featureFiles, fileOfNode, sourceFile, sourceFileExists, sourceFiles } from './files/jsx';
import { nodeLabel, titleFor } from './files/titles';

export { fileOfNode, nodeLabel };
export { conflictSubject, conflictWords } from './files/titles';

const LAYERS: Record<string, ChangeLayer> = { nodes: 'screen', features: 'screen', tokens: 'tokens', data: 'data', api: 'api', routes: 'route', tests: 'test' };
const STUDIO_LAYERS: Record<string, ChangeLayer> = { states: 'state', pages: 'canvas', demos: 'demo', plans: 'plan', whiteboards: 'canvas' };

export const WHITEBOARD_FILE = (id: string): string => `.pyro-studio/whiteboards/${id}.json`;
const testPath = (id: string, plan: TestPlan): string => plan.file || TEST_FILE(id);
type StudioKind = keyof AppSpec['studio'];
const STUDIO_FILE: Record<StudioKind, (id: string) => string> = { states: STATE_FILE, pages: PAGE_FILE, demos: DEMO_FILE, plans: PLAN_FILE, whiteboards: WHITEBOARD_FILE };
const STUDIO_KINDS = Object.keys(STUDIO_FILE) as StudioKind[];

function studioText(kind: StudioKind, value: unknown): string[] {
  if (kind === 'states') return defineFile('defineState', value as Json);
  if (kind === 'demos') return defineFile('defineDemo', value as Json);
  return jsonFile(value as Json);
}
const studioFilesOf = (spec: AppSpec, kinds: StudioKind[] = STUDIO_KINDS): string[] => kinds.flatMap((kind) => Object.keys(spec.studio?.[kind] ?? {}).map((id) => STUDIO_FILE[kind](id)));
const apiFilesOf = (spec: AppSpec): string[] => Object.values(spec.api ?? {}).map((a) => a?.file).filter((f): f is string => !!f);
const testFilesOf = (spec: AppSpec): string[] => Object.entries(spec.tests ?? {}).filter(([, plan]) => !!plan).map(([id, plan]) => testPath(id, plan));

/** Every file of the repo the demo knows, sorted. */
export function repoFiles(spec: AppSpec): string[] {
  return [...new Set([...Object.keys(FIXED_FILES), TOKEN_FILE, DB_FILE, ...sourceFiles(spec), ...apiFilesOf(spec), ...testFilesOf(spec), ...studioFilesOf(spec)])].sort();
}

/** The file's lines, or null when the repo does not have it at this spec. */
function textOrNull(spec: AppSpec, file: string): string[] | null {
  if (!file) return null;
  if (FIXED_FILES[file]) return FIXED_FILES[file]!;
  if (file === TOKEN_FILE) return themeFile(spec.tokens);
  if (file === DB_FILE) return databaseFile(spec.data);
  if (file.startsWith('.pyro-studio/')) {
    for (const kind of STUDIO_KINDS) {
      for (const [id, value] of Object.entries(spec.studio?.[kind] ?? {})) if (STUDIO_FILE[kind](id) === file) return studioText(kind, value);
    }
    return null;
  }
  for (const [id, plan] of Object.entries(spec.tests ?? {})) if (plan && testPath(id, plan) === file) return testFile(plan);
  if (Object.values(spec.api ?? {}).some((a) => a?.file === file)) return apiFile(spec, file);
  return sourceFileExists(spec, file) ? sourceFile(spec, file).lines : null;
}

/** The text of one file as the given spec has it, as lines. Empty when the repo does not have the file. */
export function fileText(spec: AppSpec, file: string): string[] {
  return textOrNull(spec, file) ?? [];
}

/** The 1-based line of a UI element in its file (see fileOfNode), for "Open in code". undefined while it is hidden or its file does not exist. */
export function lineOfNode(spec: AppSpec, id: NodeId): number | undefined {
  const file = fileOfNode(id);
  if (!file || !sourceFileExists(spec, file)) return undefined;
  return sourceFile(spec, file).nodeLine[id];
}

/** The files whose text can depend on the value at `path`, in either spec. */
function candidates(a: AppSpec, b: AppSpec, path: Path): string[] {
  const id = path.length > 1 ? String(path[1]) : undefined;
  // A half-written entry may have no file yet: it is skipped, never an error.
  const both = (of: (spec: AppSpec) => (string | undefined)[]): string[] => [...of(a), ...of(b)].filter((f): f is string => !!f);
  switch (String(path[0])) {
    case 'tokens': return [TOKEN_FILE];
    case 'data': return [DB_FILE];
    case 'api': return id ? both((s) => [s.api?.[id]?.file]) : both(apiFilesOf);
    case 'tests': return id ? both((s) => (s.tests?.[id] ? [testPath(id, s.tests[id]!)] : [])) : both(testFilesOf);
    case 'nodes': {
      const file = id ? fileOfNode(id) : undefined;
      return id ? (file ? [file] : []) : both(sourceFiles);
    }
    case 'features': return id ? featureFiles(id) : both(sourceFiles);
    case 'routes': return id ? both((s) => [s.routes?.[id]?.file]) : both(sourceFiles);
    case 'studio': {
      const kind = id && (STUDIO_KINDS as string[]).includes(id) ? (id as StudioKind) : undefined;
      if (kind && path.length > 2) return [STUDIO_FILE[kind](String(path[2]))];
      return both((s) => studioFilesOf(s, kind ? [kind] : STUDIO_KINDS));
    }
    default: return both(repoFiles);
  }
}

function editOf(file: string, before: AppSpec, after: AppSpec): FileEdit | undefined {
  const a = textOrNull(before, file);
  const b = textOrNull(after, file);
  if (!a && !b) return undefined;
  if (!a) return { file, isNew: true, hunks: [{ line: 1, del: [], add: b! }] };
  if (!b) return { file, isDeleted: true, hunks: [{ line: 1, del: a, add: [] }] };
  const hunks = diffLines(a, b);
  return hunks.length ? { file, hunks } : undefined;
}

/**
 * Describes one edit: a plain sentence, its layer, and the source files and lines it touches.
 * `spec` is the app before the edit.
 */
export function describeChange(spec: AppSpec, path: Path, before: Json | undefined, after: Json | undefined): { title: string; layer: ChangeLayer; files: FileEdit[] } {
  const layer = path[0] === 'studio' ? (STUDIO_LAYERS[String(path[1])] ?? 'canvas') : (LAYERS[String(path[0])] ?? 'screen');
  const next = setAt(spec, path, after);
  const files = [...new Set(candidates(spec, next, path))].sort().map((file) => editOf(file, spec, next)).filter((e): e is FileEdit => !!e);
  return { title: titleFor(spec, path, before, after), layer, files };
}

const order = (a: FileDiff, b: FileDiff): number => Number(a.file.startsWith('.pyro-studio/')) - Number(b.file.startsWith('.pyro-studio/')) || (a.file < b.file ? -1 : a.file > b.file ? 1 : 0);
const count = (hunks: FileEdit['hunks'], side: 'add' | 'del'): number => hunks.reduce((n, h) => n + h[side].length, 0);

/**
 * Groups changes (oldest first) into one entry per file, for diff lists: line counts, hunks merged
 * and sorted by line, and the changes that touch the file. Sorted by path, `.pyro-studio/` last.
 *
 * With `from` (the app the changes start from, e.g. Now for a workspace or the parent of a commit)
 * the diffs are worked out from the two specs, so they are right even when the recorded hunks of a
 * change are stale (a net change keeps the hunks of its last edit only).
 */
export function fileDiffs(changes: Change[], from?: AppSpec): FileDiff[] {
  const out: FileDiff[] = [];
  if (from) {
    const to = applyChanges(from, changes);
    // A change touches a file when the file's text is different after it than before it.
    const touching = new Map<string, string[]>();
    let cur = from;
    for (const c of changes) {
      const next = setAt(cur, c.path, c.after);
      for (const file of new Set(candidates(cur, next, c.path))) if (editOf(file, cur, next)) touching.set(file, [...(touching.get(file) ?? []), c.id]);
      cur = next;
    }
    for (const [file, ids] of touching) {
      const edit = editOf(file, from, to);
      if (edit) out.push({ file, added: count(edit.hunks, 'add'), removed: count(edit.hunks, 'del'), isNew: !!edit.isNew, isDeleted: !!edit.isDeleted, hunks: edit.hunks, changeIds: [...new Set(ids)] });
    }
    return out.sort(order);
  }
  const perFile = new Map<string, { edits: FileEdit[]; ids: string[] }>();
  for (const c of changes) {
    for (const edit of c.files) {
      const entry = perFile.get(edit.file) ?? { edits: [], ids: [] };
      entry.edits.push(edit);
      if (!entry.ids.includes(c.id)) entry.ids.push(c.id);
      perFile.set(edit.file, entry);
    }
  }
  for (const [file, { edits, ids }] of perFile) {
    const merged = composeEdits(edits);
    if (merged) out.push({ file, added: count(merged.hunks, 'add'), removed: count(merged.hunks, 'del'), isNew: merged.isNew, isDeleted: merged.isDeleted, hunks: merged.hunks, changeIds: ids });
  }
  return out.sort(order);
}
