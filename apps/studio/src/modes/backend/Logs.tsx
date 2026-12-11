/**
 * Logs: the chosen environment's log, newest first. A server error opens into its request, its
 * stack, the screen that made the call, the handler, why it happened in this database, and its
 * ticket: the one that tracks it, or a button that files one.
 */
import { Fragment, useMemo, useState } from 'react';
import { Bug, ExternalLink, Link2, ListTree, Ticket as TicketIcon, X } from 'lucide-react';
import { VIEWPORTS } from '@/model/types';
import type { ApiSpec, LogEntry, TicketKey } from '@/model/types';
import { AppFrame } from '@/sim/app/view';
import { fileText } from '@/sim/files';
import { A, go, setParams } from '@/shell/router';
import * as actions from '@/store/actions';
import { Badge, Banner, Button, CodeBlock, EmptyState, IconButton, Menu, SearchInput, Segmented, StatusDot, Switch, cn, toast } from '@/ui';
import type { BE } from './be';
import { clock, dayOf, envName, envSpec, plural, short, when } from './lib';
import { Disclosure, EnvChip, Method, Mono, StatusCode } from './parts';

type Level = 'all' | LogEntry['level'];
const isCrash = (l: LogEntry): boolean => (l.status ?? 0) >= 500;

export function Logs({ be }: { be: BE }) {
  const { here, env } = be;
  const { route } = here;
  const [level, setLevel] = useState<Level>('all');
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [query, setQuery] = useState('');
  const all = useMemo(() => [...env.logs].reverse(), [env.logs]);
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    return all.filter((l) => (level === 'all' || l.level === level) && (!errorsOnly || isCrash(l) || l.level === 'error') && (!q || `${l.method ?? ''} ${l.path ?? ''} ${l.message}`.toLowerCase().includes(q)));
  }, [all, level, errorsOnly, query]);
  const selected = all.find((l) => l.id === route.params.log);
  // A log line's ticket is the store's (`entry.ticket`): filing or linking sets it on every line of the same trouble.
  // A ticket filed for one crash of an endpoint tracks its later crashes in this environment too, while the ticket is open.
  const tracked = useMemo(() => {
    const open = (key: TicketKey): boolean => {
      const t = here.project.tickets[key];
      return !!t && here.project.board?.columns.find((c) => c.id === t.column)?.statusGroup !== 'done';
    };
    const out: Record<string, TicketKey> = {};
    for (const l of env.logs) if (l.ticket && isCrash(l) && open(l.ticket)) out[`${l.method} ${l.path}`] = l.ticket;
    return out;
  }, [env.logs, here.project.tickets, here.project.board]);
  const ticketOf = (l: LogEntry): TicketKey | undefined => l.ticket ?? (isCrash(l) ? tracked[`${l.method} ${l.path}`] : undefined);
  const crashes = all.filter(isCrash).length;
  const name = envName(env);

  return (
    <div className="flex min-h-0 flex-1">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="flex h-11 shrink-0 items-center gap-2 px-4">
          <Segmented aria-label="Level" size="sm" value={level} onChange={setLevel} options={[{ value: 'all', label: 'All' }, { value: 'info', label: 'Info' }, { value: 'warn', label: 'Warnings' }, { value: 'error', label: 'Errors' }]} />
          <Switch size="sm" checked={errorsOnly} onChange={setErrorsOnly} label="Errors only" className="shrink-0" />
          <SearchInput size="sm" value={query} onValueChange={setQuery} placeholder="Filter by path" className="min-w-[110px] max-w-[190px] flex-1" />
          <span className="flex-1" />
          {/* The header names the environment; with the detail open there is no room to say it twice. */}
          <span className="shrink-0 whitespace-nowrap text-xs text-muted" title={`Log of ${name}`}>
            {shown.length === all.length ? plural(all.length, 'line') : `${shown.length} of ${plural(all.length, 'line')}`}{crashes ? <> · <span className="font-medium text-bad-ink">{plural(crashes, 'server error')}</span></> : null}
          </span>
        </div>
        <div className="mx-4 mb-4 min-h-0 flex-1 overflow-auto rounded-md border border-line bg-panel scroll-thin">
          {all.length === 0 ? <EmptyState icon={ListTree} title={`No log lines in ${name} yet`} text="Requests, deploys and migrations of this environment show here." /> : (
            <table aria-label={`Log of ${name}`} className="w-full border-separate border-spacing-0 text-sm">
              <thead>
                <tr>
                  {[['Time', 'w-[84px]'], ['', 'w-[22px]'], ['Request', 'w-[1%]'], ['Status', 'w-[56px]'], ['Took', 'w-[64px] text-right'], ['Message', 'w-full']].map(([h, c], i) => (
                    <th key={i} scope="col" className={cn('sticky top-0 z-[1] h-7 whitespace-nowrap border-b border-line bg-panel-2 px-2.5 text-left text-xs font-medium text-muted', c)}>{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {shown.map((l, i) => {
                  const on = l.id === selected?.id;
                  // A log runs over days: say when the day changes, so 07:35 two days ago is not read as today.
                  const day = dayOf(l.at);
                  const newDay = i === 0 ? day !== 'Today' : day !== dayOf(shown[i - 1]!.at);
                  const ticket = ticketOf(l);
                  const cell = 'h-7 border-b border-line px-2.5';
                  return (
                    <Fragment key={l.id}>
                    {newDay && <tr><td colSpan={6} className="h-6 border-b border-line bg-panel-2 px-2.5 text-2xs font-medium text-muted">{day}</td></tr>}
                    <tr tabIndex={0} aria-selected={on} aria-label={`${clock(l.at)} ${l.method ?? ''} ${l.path ?? ''} ${l.status ?? ''} ${l.message}`.replace(/\s+/g, ' ')} onClick={() => setParams({ log: on ? undefined : l.id })} onKeyDown={(e) => { if (e.key === 'Enter') setParams({ log: l.id }); }} className={cn('cursor-default focus-ring-inset', on ? 'bg-blue-soft' : isCrash(l) ? 'bg-bad-soft/40 hover:bg-bad-soft' : 'hover:bg-hover')}>
                      <td className={cn(cell, 'whitespace-nowrap font-mono text-2xs text-muted tnum')} title={when(l.at)}>{clock(l.at)}</td>
                      <td className={cn(cell, 'px-0')}><StatusDot tone={l.level === 'error' ? 'bad' : l.level === 'warn' ? 'warn' : 'neutral'} label={l.level} /></td>
                      <td className={cn(cell, 'whitespace-nowrap')}>
                        {l.method ? <span className="flex items-center gap-2"><Method method={l.method} /><span className="font-mono text-xs text-ink">{l.path}</span></span> : <span className="text-xs text-faint">{env.kind === 'local' ? 'database' : 'deploy'}</span>}
                      </td>
                      <td className={cell}><StatusCode status={l.status} /></td>
                      <td className={cn(cell, 'whitespace-nowrap text-right font-mono text-2xs text-muted tnum')}>{l.ms != null ? `${l.ms} ms` : ''}</td>
                      <td className={cn(cell, 'max-w-0')}>
                        <span className="flex items-center gap-2">
                          <span className={cn('min-w-0 flex-1 truncate', isCrash(l) ? 'text-bad-ink' : 'text-ink')} title={l.message}>{l.message}</span>
                          {ticket && <Badge tone="violet" icon={TicketIcon}>{ticket}</Badge>}
                        </span>
                      </td>
                    </tr>
                    </Fragment>
                  );
                })}
                {shown.length === 0 && <tr><td colSpan={6} className="px-3 py-8 text-center text-sm text-muted">No line matches these filters.</td></tr>}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {selected && <Detail be={be} entry={selected} ticket={ticketOf(selected)} />}
    </div>
  );
}

/** The lines around the one that threw, with their real numbers. */
function Excerpt({ lines, line }: { lines: string[]; line: number }) {
  const from = Math.max(1, line - 5);
  const to = Math.min(lines.length, line + 2);
  if (line > lines.length) return null;
  return (
    <pre aria-label={`The handler around line ${line}`} className="m-0 overflow-x-auto rounded-md border border-line bg-panel-2 py-1.5 font-mono text-2xs leading-[17px] text-ink scroll-thin">
      {lines.slice(from - 1, to).map((text, i) => {
        const n = from + i;
        return (
          <span key={n} className={cn('flex min-w-max px-2.5', n === line && 'bg-bad-soft')}>
            <span className={cn('mr-2.5 w-5 shrink-0 select-none text-right tnum', n === line ? 'font-semibold text-bad-ink' : 'text-faint')}>{n}</span>
            <span className="whitespace-pre">{text || ' '}</span>
          </span>
        );
      })}
    </pre>
  );
}

function Detail({ be, entry, ticket }: { be: BE; entry: LogEntry; ticket?: TicketKey }) {
  const { here, env } = be;
  const { ctx, project, projectId } = here;
  const name = envName(env);
  const apiId = entry.method ? `${entry.method} ${entry.path}` : undefined;
  const spec = envSpec(project, env, ctx);
  const api: ApiSpec | undefined = apiId ? (spec.api?.[apiId] ?? ctx.spec.api?.[apiId]) : undefined;
  const crash = isCrash(entry);
  const card = ticket ? project.tickets[ticket] : undefined;
  const column = card ? project.board?.columns.find((c) => c.id === card.column)?.title : undefined;
  // Why, as far as this database can tell: the tables the endpoint needs that are missing or empty here.
  const tables = api ? [...new Set([...api.reads, ...api.writes])] : [];
  const missing = tables.filter((t) => !env.rows[t]);
  const empty = tables.filter((t) => env.rows[t] && env.rows[t]!.length === 0);
  const line = Number(/:(\d+):\d+\)?$/.exec(entry.stack?.[0] ?? '')?.[1] ?? 0);
  const screen = entry.route ? spec.routes?.[entry.route] ?? ctx.spec.routes?.[entry.route] : undefined;
  // Open tickets this line could belong to: errors and bugs first.
  const candidates = Object.values(project.tickets)
    .filter((t) => project.board?.columns.find((c) => c.id === t.column)?.statusGroup !== 'done')
    .sort((a, b) => Number(b.type === 'error') - Number(a.type === 'error') || Number(b.type === 'bug') - Number(a.type === 'bug') || b.createdAt - a.createdAt)
    .slice(0, 8);

  // Filing and linking are the store's: the ticket is set on this line and on the others of the same trouble here.
  const file = () => {
    const res = actions.createTicketFromLog(projectId, env.id, entry.id);
    if (!res.ok) return void toast(res.text, { tone: 'warn' });
    toast(`Filed ${res.key} from this error`, { tone: 'ok', description: 'It is on the board, unassigned, and Overview lists it under Waiting for you.', action: { label: `Open ${res.key}`, onClick: () => go({ w: res.key.toLowerCase(), mode: 'build' }) } });
  };
  const link = (key: TicketKey) => {
    const done = actions.linkLogToTicket(projectId, env.id, entry.id, key);
    toast(done ? `Linked to ${key}` : `This is already filed under ${key}.`, { tone: done ? 'ok' : 'info', description: done ? `Every ${apiId ?? 'such'} ${entry.status ?? ''} line in ${name} now points to it.`.replace(/\s+/g, ' ') : undefined });
  };

  return (
    <aside aria-label="Log line" className="flex w-[400px] shrink-0 flex-col border-l border-line bg-panel">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line pl-3 pr-1.5">
        {entry.method ? <><Method method={entry.method} /><span className="min-w-0 truncate font-mono text-sm font-semibold text-ink">{entry.path}</span><StatusCode status={entry.status} className="text-sm" /></> : <span className="text-sm font-semibold text-ink">{env.kind === 'local' ? 'Database' : 'Deploy'}</span>}
        <span className="flex-1" />
        <IconButton label="Close" icon={X} size="sm" onClick={() => setParams({ log: undefined })} />
      </div>
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-auto p-3 scroll-thin">
        {crash && (ticket ? (
          <Banner tone="info" icon={TicketIcon} title={`${ticket} is tracking this.`}>
            {card ? <>{card.title}. {column}{card.assignees.length ? '' : ', nobody assigned'}.</> : 'Filed from this log.'}
            <div className="mt-2"><Button size="sm" variant="primary" onClick={() => go({ w: ticket.toLowerCase(), mode: 'build' })}>Open {ticket} in Build</Button></div>
          </Banner>
        ) : (
          <Banner tone="bad" icon={Bug} title="Nobody is tracking this error.">
            A ticket gets the request, the error and where it was seen.
            <div className="mt-2 flex flex-wrap items-center gap-1.5">
              <Button size="sm" variant="primary" onClick={file}>Create a ticket from this error</Button>
              {candidates.length > 0 && (
                <Menu
                  aria-label="Link to a ticket"
                  minWidth={300}
                  items={[{ type: 'section', label: 'Open tickets' }, ...candidates.map((t) => ({ id: t.key, label: `${t.key}  ${t.title.length > 34 ? `${t.title.slice(0, 33)}…` : t.title}`, onSelect: () => link(t.key) }))]}
                  trigger={<Button size="sm" icon={Link2}>Link to a ticket</Button>}
                />
              )}
            </div>
          </Banner>
        ))}

        <dl className="flex flex-col gap-1.5">
          {([
            ['When', `${when(entry.at)} (${clock(entry.at)})`],
            ['Where', <EnvChip key="e" env={env} />],
            ...(env.kind !== 'local' ? [['Running', <span key="c"><Mono>{short(env.commit)}</Mono> <span className="text-muted">{project.commits[env.commit]?.message}</span></span>]] : []),
            ...(entry.method ? [['Request', <Mono key="r">{entry.method} {env.url.replace(/^https?:\/\//, '')}{entry.path}</Mono>]] : []),
            ...(entry.status != null ? [['Answer', <span key="s"><StatusCode status={entry.status} />{entry.ms != null ? <span className="text-muted"> in {entry.ms} ms</span> : null}</span>]] : []),
            ['Message', <span key="m" className={crash ? 'text-bad-ink' : undefined}>{entry.message}</span>],
          ] as [string, React.ReactNode][]).map(([label, value]) => (
            <div key={label} className="flex min-w-0 items-baseline gap-3">
              <dt className="w-[64px] shrink-0 text-xs text-muted">{label}</dt>
              <dd className="min-w-0 flex-1 break-words text-sm text-ink">{value}</dd>
            </div>
          ))}
        </dl>

        {crash && (missing.length > 0 || empty.length > 0) && (
          <div className="flex flex-col gap-1 rounded-sm border border-warn-line bg-warn-soft p-2 text-sm text-ink">
            <span className="text-xs font-semibold text-warn-ink">Why, in this database</span>
            {missing.map((t) => <span key={t}>The table <Mono>{t}</Mono> is not in {name}: its migration has not been applied here.</span>)}
            {empty.map((t) => <span key={t}><Mono>{t}</Mono> has no rows in {name}.{env.kind === 'preview' ? ' A preview copies the tables and the sign-in users from staging, not the app rows.' : ''}</span>)}
            {empty.length > 0 && api?.flags?.handlesEmpty === false && <span>The handler does not handle an empty list: it reads the first row without checking that there is one.</span>}
            <span><A to={be.to('database', { view: 'data', table: missing[0] ?? empty[0] })} className="text-xs font-medium text-blue-ink hover:underline">Open {missing[0] ?? empty[0]} in {name}</A></span>
          </div>
        )}

        {entry.stack && entry.stack.length > 0 && (
          <div className="flex flex-col gap-1">
            <span className="text-xs font-semibold text-ink">Error and stack</span>
            <pre aria-label="Error and stack" className="m-0 whitespace-pre-wrap break-words rounded-md border border-bad-line bg-bad-soft px-2.5 py-2 font-mono text-2xs leading-[16px] text-ink">
              <span className="font-semibold text-bad-ink">{entry.message}</span>
              {'\n'}
              {entry.stack.map((s) => `  ${s}`).join('\n')}
            </pre>
          </div>
        )}

        {entry.route && screen && (
          <ScreenNow be={be} route={entry.route} title={screen.title} />
        )}

        {entry.route && (
          <div className="flex items-center gap-2 text-sm">
            <span className="w-[64px] shrink-0 text-xs text-muted">Screen</span>
            <A to={{ mode: 'design', params: { screen: entry.route } }} className="inline-flex min-w-0 items-center gap-1.5 font-medium text-blue-ink hover:underline">
              <Mono>{entry.route}</Mono><span className="truncate">{screen?.title}</span><ExternalLink className="size-3 shrink-0" aria-hidden />
            </A>
            <span className="truncate text-xs text-muted">made the call</span>
          </div>
        )}

        {api && (
          <div className="flex flex-col gap-1.5">
            <div className="flex items-center gap-2 text-sm">
              <span className="w-[64px] shrink-0 text-xs text-muted">Handler</span>
              <A to={be.to('apis', { api: apiId })} className="min-w-0 truncate font-mono text-xs font-medium text-blue-ink hover:underline">{api.file}</A>
            </div>
            {line > 0 && <Excerpt lines={fileText(spec, api.file)} line={line} />}
            <Disclosure title="View the whole file" meta={env.kind === 'local' ? 'as this branch has it' : `at ${short(env.commit)}`}>
              <CodeBlock code={fileText(spec, api.file).join('\n')} lineNumbers highlight={line ? [line] : undefined} maxHeight={260} />
            </Disclosure>
          </div>
        )}
      </div>
    </aside>
  );
}

/** The screen that made the call, as this environment shows it now: its code and its rows. */
function ScreenNow({ be, route, title }: { be: BE; route: string; title: string }) {
  const { here, env } = be;
  const spec = envSpec(here.project, env, here.ctx);
  if (!spec.routes?.[route]) return null;
  const width = 374;
  const scale = width / VIEWPORTS.desktop.width;
  return (
    <figure aria-label={`${title} in ${envName(env)} now`} className="m-0 flex flex-col gap-1">
      <figcaption className="flex items-baseline gap-1.5 text-xs">
        <span className="font-semibold text-ink">{title} in {envName(env)} now</span>
        <span className="truncate text-muted">{env.kind === 'local' ? 'this branch, its rows' : `${short(env.commit)}, its rows`}</span>
      </figcaption>
      <div className="overflow-hidden rounded-md border border-line bg-white" style={{ width: width + 2 }}>
        <AppFrame spec={spec} rows={env.rows} route={route} viewport="desktop" interactive={false} scale={scale} />
      </div>
    </figure>
  );
}
