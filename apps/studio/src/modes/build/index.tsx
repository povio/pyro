/**
 * Build mode: where a ticket gets done. Three columns for the current workspace: the work list,
 * the ticket (chat, brief, plan, compare, map) and a live preview with its details.
 *
 * Address: #/p/<project>/w/<workspace>/build[/chat|brief|plan|compare|map]
 * Params:  screen= the preview's screen · state= the state it is shown in · details=changes|terminal|files · file= the open file
 */
import { Component } from 'react';
import type { ReactNode } from 'react';
import { BookOpen, ClipboardList, GitCompareArrows, Map as MapIcon, MessageSquare, PanelBottom, PanelRight } from 'lucide-react';
import { useSpotlightSource } from '@/shell/api';
import type { SpotlightItem } from '@/shell/api';
import { useHere } from '@/shell/here';
import { setParams } from '@/shell/router';
import { setUi, useUi } from '@/store';
import { EmptyState, SplitPane } from '@/ui';
import { ActionBar } from './ActionBar';
import { Brief } from './Brief';
import { Chat } from './chat/Chat';
import { Details } from './Details';
import { Header } from './Header';
import { detailsOf, openTab, tabOf } from './lib';
import { CompareTab, MapView, PlanTab } from './plan';
import { Preview } from './Preview';
import { WorkList } from './WorkList';

/** The Plan, Compare and Map tabs are built next door: a fault there stays in its tab. */
class TabBoundary extends Component<{ children: ReactNode; name: string }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    return this.state.failed ? <EmptyState title={`${this.props.name} could not be shown`} text="Something went wrong in this tab. The rest of Build still works." /> : this.props.children;
  }
}

const defaultPreviewWidth = (): number => Math.round(Math.min(720, Math.max(400, (typeof window === 'undefined' ? 1440 : window.innerWidth) * 0.4)));

export default function BuildMode() {
  const { route, wsId, ticketKey, ctx } = useHere();
  const tab = tabOf(route.sub);
  const details = detailsOf(route.params);
  const listHidden = useUi<boolean>('build.listHidden', false);
  const previewHidden = useUi<boolean>('build.previewHidden', false);
  const previewWidth = useUi<number>('build.previewWidth', 0) || defaultPreviewWidth();
  const detailsHeight = useUi<number>('build.detailsHeight', 300);
  // Compare and Map are pictures of the app themselves: they take the preview's room.
  const wide = tab === 'compare' || tab === 'map';

  // Cmd K: Build's own places and switches, named for what is in focus.
  const what = ticketKey ?? (ctx.workspace.kind === 'base' ? ctx.workspace.branch : ctx.workspace.title);
  const previewOn = !previewHidden && !wide;
  useSpotlightSource('build', () => {
    const icon = 'size-4 shrink-0 text-muted';
    const open = (id: 'chat' | 'brief' | 'plan' | 'compare' | 'map', title: string, hint: string, keywords: string, Icon: typeof BookOpen): SpotlightItem => ({ id: `build:${id}`, group: 'Go to', title, hint, keywords: `build ${id} ${keywords}`, icon: <Icon className={icon} aria-hidden />, run: () => openTab(id) });
    // The preview and its details sit beside Chat, Brief and Plan: from Compare or the Map, showing them goes back to Chat.
    const showPreview = () => {
      setUi('build.previewHidden', false);
      if (wide) openTab('chat');
    };
    return [
      open('chat', 'Open the chat', `${what}: the conversation with the agent`, 'agent messages conversation', MessageSquare),
      open('brief', 'Open the brief', `${what}: the problem and the acceptance criteria`, 'ticket criteria story problem', BookOpen),
      open('plan', 'Open the plan', `${what}: what will change, layer by layer`, 'change plan data api screens tests approve', ClipboardList),
      open('compare', 'Open Compare', `${what}: Now · Planned · Built`, 'now planned built drift difference', GitCompareArrows),
      open('map', 'Open the map', `${what}: sitemap, user flow, data model, whiteboard`, 'sitemap user flow data model whiteboard diagram', MapIcon),
      { id: 'build:preview', group: 'Actions', title: 'Toggle preview', hint: previewOn ? 'Hide the running app beside the ticket' : 'Show the running app beside the ticket', keywords: 'build show hide preview before after split running app', icon: <PanelRight className={icon} aria-hidden />, run: () => (previewOn ? setUi('build.previewHidden', true) : showPreview()) },
      { id: 'build:details', group: 'Actions', title: details && previewOn ? 'Hide details' : 'Show details', hint: 'Changes, terminal and files of this workspace', keywords: 'build details changes terminal files diff commits', icon: <PanelBottom className={icon} aria-hidden />, run: () => {
        if (details && previewOn) return setParams({ details: undefined });
        showPreview();
        // (After the tab has changed: the details are a param of the address.)
        setTimeout(() => setParams({ details: details ?? 'changes' }), 0);
      } },
    ];
  }, [what, previewOn, wide, details]);

  const bar = <ActionBar />;
  const middle = (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-bg">
      <Header tab={tab} listHidden={listHidden} previewHidden={previewHidden && !wide} onShowList={() => setUi('build.listHidden', false)} onShowPreview={() => setUi('build.previewHidden', false)} />
      {tab === 'chat' ? (
        <Chat bar={bar} />
      ) : (
        <>
          <div className="flex min-h-0 flex-1 flex-col overflow-auto scroll-thin">
            {tab === 'brief' ? <Brief /> : (
              <TabBoundary key={`${tab}:${wsId}`} name={tab === 'plan' ? 'Plan' : tab === 'compare' ? 'Compare' : 'Map'}>
                {tab === 'plan' ? <PlanTab /> : tab === 'compare' ? <CompareTab /> : <MapView />}
              </TabBoundary>
            )}
          </div>
          {bar}
        </>
      )}
    </div>
  );
  const preview = <Preview onCollapse={() => setUi('build.previewHidden', true)} />;
  const right = details ? (
    <SplitPane direction="vertical" fixed="second" size={detailsHeight} onResize={(n) => setUi('build.detailsHeight', n)} min={140} max={720} minOther={220} label="Resize details" className="min-h-0 flex-1">
      {preview}
      <Details tab={details} />
    </SplitPane>
  ) : preview;

  return (
    <div className="flex min-h-0 flex-1">
      {!listHidden && <WorkList onCollapse={() => setUi('build.listHidden', true)} />}
      {previewHidden || wide ? middle : (
        <SplitPane fixed="second" size={previewWidth} onResize={(n) => setUi('build.previewWidth', n)} min={360} max={960} minOther={400} label="Resize the preview" className="min-h-0 min-w-0 flex-1">
          {middle}
          {right}
        </SplitPane>
      )}
    </div>
  );
}
