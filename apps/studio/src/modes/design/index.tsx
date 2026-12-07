/**
 * Design mode: the canvas of the current workspace, with no sub-tabs. Variants live on it, beside
 * what they vary; `design/variants` (an older address) opens the canvas with them in view.
 * Demos (once Design's Tours) are their own mode.
 */
import { Suspense, lazy } from 'react';
import { Spinner } from '@/ui';

const CanvasView = lazy(() => import('./canvas'));

export default function DesignMode() {
  return (
    <Suspense fallback={<div className="grid flex-1 place-items-center"><Spinner /></div>}>
      <CanvasView />
    </Suspense>
  );
}
