/**
 * Reading and changing an AppSpec by path. Pure, immutable, structurally shared:
 * setAt returns a new object and reuses every untouched branch, so React can compare by identity.
 */
import type { AppSpec, Json, Path } from './types';

export function getAt(root: unknown, path: Path): Json | undefined {
  let cur: any = root;
  for (const key of path) {
    if (cur == null || typeof cur !== 'object') return undefined;
    cur = cur[key as any];
  }
  return cur as Json | undefined;
}

/** Sets the value at path. `undefined` removes the key. Missing parents are created as objects. */
export function setAt<T>(root: T, path: Path, value: Json | undefined): T {
  if (path.length === 0) return value as unknown as T;
  const [head, ...rest] = path;
  const src: any = root != null && typeof root === 'object' ? root : {};
  const child = rest.length ? setAt(src[head as any], rest, value) : value;
  if (Array.isArray(src)) {
    const next = src.slice();
    if (child === undefined) next.splice(Number(head), 1);
    else next[Number(head)] = child;
    return next as unknown as T;
  }
  if (child === undefined) {
    if (!(head in src)) return root;
    const { [head as string]: _gone, ...keep } = src;
    return keep as T;
  }
  if (src[head as any] === child) return root;
  return { ...src, [head]: child } as T;
}

export function applyChange(spec: AppSpec, change: { path: Path; after: Json | undefined }): AppSpec {
  return setAt(spec, change.path, change.after);
}
export function applyChanges(spec: AppSpec, changes: readonly { path: Path; after: Json | undefined }[]): AppSpec {
  let out = spec;
  for (const c of changes) out = setAt(out, c.path, c.after);
  return out;
}

export function pathKey(path: Path): string {
  return path.join('/');
}
/** True when `path` is `prefix` or lies under it. */
export function pathUnder(path: Path, prefix: Path): boolean {
  if (prefix.length > path.length) return false;
  for (let i = 0; i < prefix.length; i++) if (String(path[i]) !== String(prefix[i])) return false;
  return true;
}
/** True when two paths touch the same value: equal, or one contains the other. */
export function pathsOverlap(a: Path, b: Path): boolean {
  return pathUnder(a, b) || pathUnder(b, a);
}

export function deepEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (a == null || b == null || typeof a !== 'object' || typeof b !== 'object') return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (!deepEqual(a[i], b[i])) return false;
    return true;
  }
  const ka = Object.keys(a as object);
  const kb = Object.keys(b as object);
  if (ka.length !== kb.length) return false;
  for (const k of ka) if (!deepEqual((a as any)[k], (b as any)[k])) return false;
  return true;
}

/**
 * Collapses a list of changes to their net effect per path: first `before`, last `after`.
 * Changes that end where they started are dropped. Order of first appearance is kept.
 */
export function netChanges<C extends { path: Path; before: Json | undefined; after: Json | undefined }>(changes: readonly C[]): C[] {
  const byKey = new Map<string, C>();
  for (const c of changes) {
    const key = pathKey(c.path);
    const prev = byKey.get(key);
    byKey.set(key, prev ? { ...c, before: prev.before } : c);
  }
  return [...byKey.values()].filter((c) => !deepEqual(c.before, c.after));
}
