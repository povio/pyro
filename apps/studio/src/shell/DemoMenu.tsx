/**
 * The avatar menu: who you are, the theme, and the demo's controls (agent speed, what the
 * teammates do, the accounts, reset). Everything here is about the demo, not the project.
 */
import { Monitor, Moon, RotateCcw, Sun } from 'lucide-react';
import type { Accounts } from '@/model/types';
import { getState, useMe, useProject, useStudio } from '@/store';
import * as actions from '@/store/actions';
import { Avatar, Button, Popover, Segmented, StatusDot, toast } from '@/ui';
import * as compat from './compat';
import type { Theme } from './compat';
import * as flows from './flows';
import { useRoute } from './router';

const ACCOUNTS: { id: keyof Accounts; label: string }[] = [
  { id: 'github', label: 'GitHub' },
  { id: 'claude', label: 'Claude Code' },
  { id: 'codex', label: 'Codex' },
  { id: 'robodev', label: 'Robodev' },
  { id: 'boards', label: 'Povio Boards' },
];
const Title = ({ children }: { children: string }) => <h3 className="text-2xs font-medium text-faint">{children}</h3>;

export function DemoMenu() {
  const route = useRoute();
  const me = useMe();
  const project = useProject(route.project);
  const first = useStudio((s) => s.projects[s.projectOrder[0] ?? '']);
  const speed = useStudio((s) => s.demo.agentSpeed);
  const accounts = useStudio((s) => s.accounts);
  const theme = compat.useTheme();
  const person = (project ?? first)?.people.find((x) => x.id === me);
  const name = person?.name ?? 'You';
  // Recomputed on every render: the store changes whenever a teammate could act.
  const teammates = project ? compat.teammateActions(project.id) : [];

  const reset = (close: () => void) => {
    close();
    void flows.resetDemo();
  };

  return (
    <Popover
      aria-label="You and the prototype"
      placement="bottom-end"
      padded={false}
      width={312}
      autoFocus="panel"
      trigger={
        <button type="button" aria-label={`${name}: you and the prototype`} className="ml-1 flex shrink-0 rounded-full">
          <Avatar name={name} color={person?.color} />
        </button>
      }
    >
      {({ close }) => (
        <div className="flex flex-col">
          <div className="flex items-center gap-2.5 border-b border-line px-3 py-3">
            <Avatar name={name} color={person?.color} size="lg" />
            <div className="flex min-w-0 flex-col">
              <span className="truncate text-sm font-semibold">{name}</span>
              <span className="truncate text-xs text-muted">{person?.role ?? 'Developer'} · the prototype has one seat, yours</span>
            </div>
          </div>
          <div className="flex flex-col gap-3 px-3 py-3">
            <div className="flex flex-col gap-1.5">
              <Title>Theme</Title>
              <Segmented<Theme>
                block
                aria-label="Theme"
                value={theme}
                onChange={compat.setTheme}
                options={[{ value: 'system', label: 'System', icon: Monitor }, { value: 'light', label: 'Light', icon: Sun }, { value: 'dark', label: 'Dark', icon: Moon }]}
              />
            </div>
            <div className="flex flex-col gap-1.5">
              <Title>Agent speed</Title>
              <Segmented
                block
                aria-label="Agent speed"
                value={speed}
                onChange={actions.setAgentSpeed}
                options={[{ value: 'live', label: 'Live' }, { value: 'fast', label: 'Fast' }, { value: 'paused', label: 'Paused' }]}
              />
            </div>
            {project && (
              <div className="flex flex-col gap-1.5">
                <Title>Teammates</Title>
                {teammates.length === 0 ? (
                  <p className="text-xs text-muted">Nothing for a teammate to do right now.</p>
                ) : (
                  <div className="flex flex-col gap-1">
                    {teammates.map((t) => (
                      <div key={t.id} className="flex flex-col">
                        <Button
                          block
                          size="sm"
                          disabled={t.disabled}
                          title={t.reason}
                          className="justify-start"
                          onClick={() => {
                            const before = getState().projects[project.id];
                            const res = compat.runTeammate(project.id, t.id);
                            const after = getState().projects[project.id];
                            if (!res.ok) return void toast(res.text ?? 'That is not possible right now.', { tone: 'warn' });
                            // What happened, in words: not the button's own label.
                            const news = before && after ? compat.teammateNews(t.id, before, after, me) : undefined;
                            toast(news?.text ?? res.text ?? t.label, { tone: 'info', description: news?.description });
                          }}
                        >
                          {t.label}
                        </Button>
                        {t.disabled && t.reason && <span className="px-0.5 pt-0.5 text-2xs text-muted">{t.reason}</span>}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
            <div className="flex flex-col gap-1.5">
              <Title>Accounts</Title>
              <ul className="flex flex-col gap-1">
                {ACCOUNTS.map((a) => {
                  const acc = accounts[a.id] as { signedIn: boolean; user?: string };
                  return (
                    <li key={a.id} className="flex items-center gap-2 text-sm">
                      <StatusDot tone={acc.signedIn ? 'ok' : 'neutral'} hollow={!acc.signedIn} />
                      <span className="flex-1">{a.label}</span>
                      <span className="text-xs text-muted">{acc.signedIn ? (acc.user ?? 'Signed in') : 'Not signed in'}</span>
                    </li>
                  );
                })}
              </ul>
            </div>
          </div>
          <div className="flex items-center justify-between border-t border-line bg-panel-2 px-3 py-2">
            <span className="text-xs text-muted">Simulated in the browser</span>
            <Button size="sm" variant="ghost" icon={RotateCcw} onClick={() => reset(close)}>Reset prototype</Button>
          </div>
        </div>
      )}
    </Popover>
  );
}
