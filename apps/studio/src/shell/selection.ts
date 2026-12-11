/**
 * How long a selection lasts. Modes report what is selected (`setSelection` in api.ts) and Cmd K and
 * Build's composer start from it. It is kept across modes, and dropped when the workspace changes or
 * when the selected screen or element no longer exists in the workspace (an undo, a discard, an
 * update from main). The user clears it where it is shown (the chip's remove button).
 */
import { useEffect } from 'react';
import type { AppSpec, NodeId } from '@/model/types';
import { nodeMeta } from '@/sim/app/nodes';
import { getSelection, selectionPlace, setSelection, useSelection } from './api';
import type { Selection } from './api';
import { useHereMaybe } from './here';

/** Is the element part of this app? One that belongs to a feature is there only where the feature is on. */
function nodeExists(spec: AppSpec, id: NodeId): boolean {
  const meta = nodeMeta(id);
  if (meta.feature && !spec.features[meta.feature]) return false;
  return meta.route === '*' || meta.route in spec.routes;
}
/** Does what is selected still exist in this app? */
export function selectionExists(spec: AppSpec, sel: Selection): boolean {
  if (sel.route && !(sel.route in spec.routes)) return false;
  return !sel.node || nodeExists(spec, sel.node);
}

/** Mounted once by the shell. */
export function useSelectionGuard(): void {
  const here = useHereMaybe();
  const selection = useSelection();
  const place = here ? `${here.projectId}|${here.wsId}` : '';
  const spec = here?.ctx.spec;
  useEffect(() => {
    // Read now, not from this render: a mode that mounted in the same pass may have just reported its own.
    const current = getSelection();
    if (!current) return;
    // Made in another workspace (or the project was left): it is not about what is shown now.
    if (selectionPlace() !== place) return void setSelection(null);
    if (spec && !selectionExists(spec, current)) setSelection(null);
  }, [selection, place, spec]);
}
