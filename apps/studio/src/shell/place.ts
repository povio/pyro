/**
 * Where you were in each project. The store remembers the workspace (`lastWorkspace`); the mode you
 * had it open in is view state, kept in the `ui` bag. The projects home reads both, so a project
 * opens where you left it.
 */
import { useEffect } from 'react';
import type { Project, Workspace } from '@/model/types';
import { getState, setUi, useStudio, useUi } from '@/store';
import { MODES, useRoute } from './router';
import type { Mode, To } from './router';

const KEY = 'shell.lastMode';
type LastModes = { [project: string]: string };
const NONE: LastModes = {};

/** Mounted once by the shell: notes the mode whenever a workspace is on screen. Overview is not a workspace's mode. */
export function useRememberPlace(): void {
  const route = useRoute();
  useEffect(() => {
    const { project, w, mode } = route;
    if (!project || !w || !mode || mode === 'overview' || !getState().projects[project]) return;
    const all = (getState().ui[KEY] ?? NONE) as LastModes;
    if (all[project] !== mode) setUi(KEY, { ...all, [project]: mode });
  }, [route]);
}

export interface LastPlace {
  /** The workspace you were last on, when it is still there to go back to. */
  workspace?: Workspace;
  /** The address that brings you back to it, in the mode you had it open in. */
  to?: To;
}
/** Where you were in a project, if you were in one of its workspaces. */
export function useLastPlace(p: Project): LastPlace {
  const lastId = useStudio((s) => s.lastWorkspace[p.id]);
  const modes = useUi<LastModes>(KEY, NONE);
  const ws = lastId ? p.workspaces[lastId] : undefined;
  if (!ws || ws.status === 'discarded' || ws.status === 'merged') return {};
  const stored = modes[p.id] as Mode | undefined;
  const mode: Mode = stored && MODES.includes(stored) && stored !== 'overview' && (stored !== 'backend' || p.backend.linked) ? stored : 'build';
  return { workspace: ws, to: { project: p.id, w: ws.id, mode, sub: [], params: {} } };
}
