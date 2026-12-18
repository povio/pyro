/**
 * dev/plan.html: the Plan and Compare tabs and the Map on their own, under the plain dev bar,
 * at the same address they have inside Build (…/build/plan, /compare, /map).
 * It is the app's frame without the modes, so nothing else is on the page.
 * `?col=1` narrows them to the width of Build's middle column.
 */
import { StrictMode, useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { DevBar } from '@/shell/DevBar';
import { useHereMaybe } from '@/shell/here';
import { go, setParams, useRoute } from '@/shell/router';
import { startClock } from '@/store/agent';
import { EmptyState, Switch, Tabs, Toaster } from '@/ui';
import { CompareTab, MapView, PlanTab } from './index';
import '@/index.css';

type Tab = 'plan' | 'compare' | 'map';

function PlanDev() {
  const here = useHereMaybe();
  const route = useRoute();
  useEffect(() => startClock(), []);
  const tab: Tab = route.sub[0] === 'compare' || route.sub[0] === 'map' ? route.sub[0] : 'plan';
  const narrow = route.params.col === '1';
  return (
    <div className="flex h-screen min-h-0 flex-col bg-bg text-sm text-ink">
      <DevBar />
      {!here ? (
        <EmptyState title="Open a workspace" text="Add #/p/acme-web/w/acme-160/build/plan to the address." />
      ) : (
        <main className="flex min-h-0 flex-1 flex-col">
          <div className="flex h-9 shrink-0 items-center gap-3 border-b border-line bg-panel px-3">
            <span className="font-mono text-xs text-muted">{here.ticketKey ?? here.wsId}</span>
            <Tabs size="sm" aria-label="Build tab" value={tab} onChange={(t: Tab) => go({ mode: 'build', sub: [t], params: route.params })} items={[{ value: 'plan', label: 'Plan' }, { value: 'compare', label: 'Compare' }, { value: 'map', label: 'Map' }]} />
            <span className="flex-1" />
            <Switch size="sm" checked={narrow} onChange={(on) => setParams({ col: on ? '1' : undefined })} label="Column width" />
          </div>
          <div className="flex min-h-0 flex-1 justify-center">
            <div className={narrow ? 'flex min-h-0 w-[680px] flex-col border-x border-line' : 'flex min-h-0 w-full flex-col'}>
              {tab === 'plan' ? <PlanTab /> : tab === 'compare' ? <CompareTab /> : <MapView />}
            </div>
          </div>
        </main>
      )}
      <Toaster />
    </div>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <PlanDev />
  </StrictMode>,
);
