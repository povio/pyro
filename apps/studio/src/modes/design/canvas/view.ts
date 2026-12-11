/**
 * The canvas's own view state: page, camera, selection, tool, tabs. Kept in memory per project and
 * workspace, so switching workspace and coming back finds the canvas as it was left.
 * None of this is a fact about the project: nothing here is saved on the branch.
 */
import type { NodeId, ScreenFrame } from '@/model/types';
import type { Camera } from './geometry';

export type Tool = 'select' | 'hand' | 'comment' | 'interact';
export type RightTab = 'design' | 'tokens' | 'code';
/** Which app the frames are drawn from: main's ("before"), this branch's ("after"), or the selected screen with both. */
export type CompareView = 'before' | 'after' | 'split';

export interface Sel {
  /** Selected screens (frame ids). The first one is the one the panes show. */
  frames: string[];
  /** The selected element, on the first selected screen. */
  node?: NodeId;
  /** More elements on that screen, picked with shift (a variant can vary several). The panes show `node`. */
  nodes?: NodeId[];
  /** The frame the selection was made in: `<frame>|<state>|<viewport>|<side>`. */
  cell?: string;
  /** Selected notes. */
  notes?: string[];
  link?: string;
}
export const NO_SEL: Sel = { frames: [] };

export interface ViewState {
  page?: string;
  /** Camera per page. A page without one is fitted when it is first shown. */
  cams: Record<string, Camera>;
  sel: Sel;
  tool: Tool;
  tab: RightTab;
  compare: CompareView;
  /** Screens shown on a page without being saved on it (opened from a link), per page. */
  extra: Record<string, ScreenFrame[]>;
}

const views = new Map<string, ViewState>();
const lastOf = new Map<string, string>();

export const viewKey = (projectId: string, wsId: string): string => `${projectId}|${wsId}`;

/** The view of a workspace. A workspace seen for the first time starts from the view you came from (a new branch keeps your page and zoom). */
export function loadView(projectId: string, wsId: string): ViewState {
  const key = viewKey(projectId, wsId);
  const hit = views.get(key);
  if (hit) return hit;
  const from = lastOf.get(projectId);
  const prev = from ? views.get(from) : undefined;
  const fresh: ViewState = prev
    ? { ...prev, cams: { ...prev.cams }, extra: {}, tool: prev.tool === 'interact' ? 'select' : prev.tool }
    : { cams: {}, sel: NO_SEL, tool: 'select', tab: 'design', compare: 'after', extra: {} };
  views.set(key, fresh);
  return fresh;
}
export function saveView(projectId: string, wsId: string, view: ViewState): void {
  const key = viewKey(projectId, wsId);
  views.set(key, view);
  lastOf.set(projectId, key);
}

/** Screens copied with mod+c. Lives as long as the tab. */
export const clipboard: { frames: ScreenFrame[] } = { frames: [] };
