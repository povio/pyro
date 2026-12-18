/**
 * The app frame: a top bar, then the mode the address names. One app, one store, one address.
 * The frame fills the window and clips: the window itself never scrolls, only panes inside it do.
 */
import { Component, Suspense, lazy, useEffect } from 'react';
import type { ComponentType, ReactNode } from 'react';
import { RotateCw } from 'lucide-react';
import { startClock } from '@/store/agent';
import * as actions from '@/store/actions';
import { Button, EmptyState, Spinner, Toaster } from '@/ui';
import { useHereMaybe } from './here';
import { A, MODE_LABEL, go, movedAddress, useRoute } from './router';
import type { Mode } from './router';

type View = 'home' | Mode;
const LOADERS: Record<View, () => Promise<{ default: ComponentType }>> = {
  home: () => import('@/modes/home'),
  overview: () => import('@/modes/overview'),
  build: () => import('@/modes/build'),
  design: () => import('@/modes/design'),
  test: () => import('@/modes/test'),
  demo: () => import('@/modes/demo'),
  backend: () => import('@/modes/backend'),
};
/**
 * The views, each loaded the first time it is shown. A view whose load failed stays failed in React,
 * so "Try again" puts a new one in its place: it loads again, and when that fails too the page reloads.
 */
const VIEWS = new Map<View, ComponentType>();
const viewOf = (name: View): ComponentType => {
  let view = VIEWS.get(name);
  if (!view) VIEWS.set(name, (view = lazy(LOADERS[name])));
  return view;
};
const loadAgain = (name: View): void =>
  void VIEWS.set(name, lazy(() => LOADERS[name]().catch((error: unknown) => {
    window.location.reload();
    throw error;
  })));
/** A part of the app that could not be fetched (a dropped connection), as opposed to a fault in it. */
const notLoaded = (error: unknown): boolean => /dynamically imported module|importing a module script failed|failed to fetch|loading chunk|error loading/i.test(String((error as Error)?.message ?? error));

/**
 * A view that failed to load or to draw says so in a sentence, with a way out, instead of leaving the
 * window blank. It looks the view up itself on every render, so after "Try again" it draws the new one.
 */
class ViewBoundary extends Component<{ name: View; children: (view: ComponentType) => ReactNode }, { error: unknown; tried: boolean }> {
  state: { error: unknown; tried: boolean } = { error: null, tried: false };
  static getDerivedStateFromError(error: unknown) {
    return { error };
  }
  retry = () => {
    // The second time, or for a fault in the view itself, a fresh page is the way back.
    if (this.state.tried || !notLoaded(this.state.error)) return window.location.reload();
    loadAgain(this.props.name);
    this.setState({ error: null, tried: true });
  };
  render() {
    const { error } = this.state;
    if (!error) return this.props.children(viewOf(this.props.name));
    const what = this.props.name === 'home' ? 'Projects' : MODE_LABEL[this.props.name];
    return (
      <EmptyState
        title={notLoaded(error) ? `${what} did not load` : `${what} stopped working`}
        text={notLoaded(error) ? 'Part of the app could not be fetched. Nothing you did is lost.' : 'Something went wrong while showing it. Nothing you did is lost.'}
        action={<Button variant="primary" icon={RotateCw} onClick={this.retry}>Try again</Button>}
      />
    );
  }
}

export function App({ bar, overlays }: { bar: ReactNode; overlays?: ReactNode }) {
  const route = useRoute();
  const here = useHereMaybe();

  useEffect(() => startClock(), []);
  useEffect(() => {
    if (route.project) actions.touchProject(route.project);
  }, [route.project]);
  // Remember the workspace each project was last on, so Overview → Build returns to it.
  useEffect(() => {
    if (here && route.w) actions.setLastWorkspace(here.projectId, here.wsId);
  }, [here?.projectId, here?.wsId, route.w]);
  // An address from before a move (Design's Tours are the Demo mode now) settles on where that is now. The route already reads it so.
  useEffect(() => {
    if (movedAddress(location.hash)) go({}, { replace: true });
  }, [route]);
  // An address that names a ticket whose work has since started, or a workspace by another spelling, settles on the workspace id.
  useEffect(() => {
    if (here && route.w && here.wsId !== route.w && here.ctx.workspace.kind !== 'base') go({ w: here.wsId }, { replace: true });
  }, [here?.wsId, route.w]);

  const name: View | undefined = !route.project ? 'home' : route.mode;
  const loading = <div className="grid flex-1 place-items-center"><Spinner /></div>;
  const missing = <EmptyState title="This project is not here" text="It may have been removed, or the link is from another machine." action={<A to={{ home: true }} className="text-blue-ink underline">All projects</A>} />;
  return (
    // Fixed to the window and clipped (not a scroll box): nothing inside can make the window scroll or push the bar out.
    <div className="fixed inset-0 flex flex-col overflow-clip bg-bg text-sm text-ink">
      {bar}
      <main className="flex min-h-0 flex-1 flex-col">
        {!name || (route.project && !here) ? (
          missing
        ) : (
          <ViewBoundary key={`${route.project ?? ''}:${name}`} name={name}>
            {(View) => (
              <Suspense fallback={loading}>
                {/* The key makes a mode start fresh when the project changes, and keeps it mounted across workspaces. */}
                <View key={here?.projectId ?? 'home'} />
              </Suspense>
            )}
          </ViewBoundary>
        )}
      </main>
      {overlays}
      {/* Bottom left, above anything a mode docks there (data-docked): never on the top bar, a mode's header or an open menu. */}
      <Toaster position="bottom-left" />
    </div>
  );
}
