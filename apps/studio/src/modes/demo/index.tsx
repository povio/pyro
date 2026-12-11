/**
 * Demo mode: guided walkthroughs of this branch's app, played live or exported as a narrated video.
 * Demos are files on the branch (spec.studio.demos, shown as .pyro-studio/demos/<id>.ts), so a demo
 * changes with the feature it explains, and the same demo on main keeps main's narration.
 *
 *   demo                      the library   ?folder= &status= &q= &sort=
 *   demo/<demoId>             the editor    ?step=<stepId>   ?play=1 plays it
 *
 * Demos were Design's Tours: the router reads an old design/tours[/<id>] address as demo[/<id>].
 */
import { useRoute } from '@/shell/router';
import { Editor } from './Editor';
import { Library } from './Library';

export default function DemoMode() {
  const demoId = useRoute().sub[0];
  return demoId ? <Editor key={demoId} demoId={demoId} /> : <Library />;
}
