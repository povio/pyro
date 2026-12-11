/**
 * A plain top bar for checking one mode on its own (dev/modes.html). Not the product's top bar:
 * that is TopBar.tsx. This one is deliberately boring and stays as it is.
 */
import { summarize, visibleWorkspaces } from '@/model/workspace';
import { useMe, useProject, useStudio } from '@/store';
import * as actions from '@/store/actions';
import { Button, Logo, Pill, Select, Tabs } from '@/ui';
import { shell } from './api';
import { useHereMaybe } from './here';
import { A, MODES, MODE_LABEL, go, useRoute } from './router';
import type { Mode } from './router';

export function DevBar() {
  const route = useRoute();
  const here = useHereMaybe();
  const project = useProject(route.project);
  const me = useMe();
  const speed = useStudio((s) => s.demo.agentSpeed);
  if (!project) return <div className="flex h-10 items-center gap-3 border-b border-line bg-panel px-3"><A to={{ home: true }}><Logo size={18} wordmark /></A></div>;
  const spaces = visibleWorkspaces(project, me).filter((w) => w.status !== 'discarded');
  const tickets = Object.values(project.tickets).filter((t) => !spaces.some((w) => w.ticket === t.key));
  const modes = MODES.filter((m) => m !== 'backend' || project.backend.linked);
  const sum = here ? summarize(project, here.ctx.workspace, me) : undefined;
  return (
    <div className="flex h-10 shrink-0 items-center gap-3 border-b border-line bg-panel px-3 text-sm">
      <A to={{ home: true }} aria-label="Projects"><Logo size={18} /></A>
      <span className="font-medium">{project.name}</span>
      <Select
        size="sm"
        value={route.w ?? ''}
        onChange={(w) => go({ w, mode: route.mode === 'overview' ? 'build' : route.mode })}
        placeholder="Workspace"
        options={[
          ...spaces.map((w) => ({ value: w.id, label: w.ticket ? `${w.ticket} ${w.title}` : w.title, hint: w.branch })),
          ...tickets.map((t) => ({ value: t.key.toLowerCase(), label: `${t.key} ${t.title}`, hint: 'not started' })),
        ]}
      />
      {here && <Pill mono>{here.ctx.workspace.branch}</Pill>}
      {sum && sum.unsaved > 0 && <span className="text-warn-ink">{sum.unsaved} unsaved</span>}
      <Tabs variant="pill" size="sm" value={route.mode ?? 'overview'} onChange={(m: Mode) => go({ mode: m })} items={modes.map((m) => ({ value: m, label: MODE_LABEL[m] }))} />
      <span className="flex-1" />
      <Select size="sm" value={speed} onChange={(v) => actions.setAgentSpeed(v)} options={[{ value: 'live', label: 'Agents: live' }, { value: 'fast', label: 'Agents: fast' }, { value: 'paused', label: 'Agents: paused' }]} />
      <Button size="sm" onClick={() => actions.resetDemo()}>Reset prototype</Button>
      {here && <Button size="sm" onClick={() => shell.save(here)}>Save</Button>}
      {here && <Button size="sm" variant="primary" onClick={() => shell.share(here)}>Share</Button>}
    </div>
  );
}
