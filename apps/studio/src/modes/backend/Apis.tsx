/**
 * APIs: the endpoints of this branch (ctx.spec.api), and "Try it" against the chosen environment.
 * The handler that answers is the one that environment runs, which is not always this branch's.
 */
import { useEffect, useMemo, useState } from 'react';
import { Code2, Globe, Lock, Play, ShieldCheck } from 'lucide-react';
import { deepEqual } from '@/model/spec';
import type { ApiId, ApiSpec, Json } from '@/model/types';
import type { ApiAnswer } from '@/sim/backend';
import { fileText } from '@/sim/files';
import { A } from '@/shell/router';
import { getState } from '@/store';
import * as actions from '@/store/actions';
import { Badge, Banner, Button, CodeBlock, EmptyState, Select, Textarea, cn } from '@/ui';
import type { BE } from './be';
import { AUTH_LABEL, apiChange, envName, envSpec, exampleBody, short } from './lib';
import type { Mark } from './lib';
import { Block, Disclosure, EnvChip, MarkBadge, Method, Mono, StatusCode } from './parts';

const REASON: Record<number, string> = { 200: 'OK', 401: 'Not signed in', 402: 'Payment refused', 404: 'Not found', 422: 'Not valid', 500: 'Server error', 503: 'Not running' };
const AUTH_ICON = { public: Globe, user: Lock, admin: ShieldCheck };

export function Apis({ be }: { be: BE }) {
  const { here, env } = be;
  const { ctx, route } = here;
  const apis = Object.entries(ctx.spec.api ?? {});
  const markOf = (id: ApiId, api: ApiSpec): Mark | undefined => {
    const was = ctx.now.api?.[id];
    return !was ? 'new' : deepEqual(was, api) ? undefined : 'changed';
  };
  const selectedId = ctx.spec.api[route.params.api ?? ''] ? route.params.api! : apis[0]?.[0];
  const api = selectedId ? ctx.spec.api[selectedId] : undefined;

  if (!api || !selectedId) return <div className="grid min-h-0 flex-1 place-items-center"><EmptyState icon={Code2} title="No endpoints yet" text="This branch defines no API handlers in apps/robodev-be/src/api." /></div>;
  const mark = markOf(selectedId, api);
  const was = ctx.now.api?.[selectedId];

  return (
    <div className="flex min-h-0 flex-1">
      <aside aria-label="Endpoints" className="flex w-[292px] shrink-0 flex-col border-r border-line bg-panel">
        <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3">
          <span className="text-xs font-semibold text-ink">Endpoints</span>
          <span className="text-xs text-muted">{apis.length} on this branch</span>
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1.5 scroll-thin">
          {apis.map(([id, a]) => {
            const on = id === selectedId;
            return (
              <A key={id} to={be.to('apis', { api: id })} aria-current={on ? 'true' : undefined} className={cn('flex flex-col gap-0.5 rounded-sm px-2 py-1.5 focus-ring-inset', on ? 'bg-blue-soft' : 'hover:bg-hover')}>
                <span className="flex items-center gap-2">
                  <Method method={a.method} />
                  <span className="min-w-0 flex-1 truncate font-mono text-xs font-medium text-ink">{a.path}</span>
                  <MarkBadge mark={markOf(id, a)} />
                </span>
                <span className="truncate pl-[48px] text-xs text-muted">{a.summary}</span>
              </A>
            );
          })}
        </div>
      </aside>

      <div className="min-h-0 min-w-0 flex-1 overflow-auto scroll-thin">
        <div className="flex max-w-[900px] flex-col gap-3 p-4">
          <div className="flex items-center gap-2">
            <Method method={api.method} />
            <h2 className="font-mono text-base font-semibold text-ink">{api.path}</h2>
            <MarkBadge mark={mark} />
            <Badge icon={AUTH_ICON[api.auth]}>{AUTH_LABEL[api.auth]}</Badge>
          </div>
          <p className="-mt-1 text-sm text-ink">{api.summary}</p>
          {mark === 'changed' && was && (
            <Banner tone="info" title="Changed on this branch.">
              It differs from {ctx.project.baseBranch} in {apiChange(was, api)}.{was.summary !== api.summary ? <> On {ctx.project.baseBranch} it reads: "{was.summary}".</> : null}
            </Banner>
          )}

          <Block flush>
            <dl className="flex flex-col">
              <Line label="Who may call it">{AUTH_LABEL[api.auth]}{api.auth === 'public' ? ', signed in or not' : api.auth === 'admin' ? ' of the team' : ''}</Line>
              <Line label="Reads">{api.reads.length ? <Tables be={be} names={api.reads} /> : <span className="text-faint">nothing</span>}</Line>
              <Line label="Writes">{api.writes.length ? <Tables be={be} names={api.writes} /> : <span className="text-faint">nothing</span>}</Line>
              <Line label="Screens that use it">
                {api.usedBy.length ? (
                  <span className="flex flex-wrap gap-1">
                    {api.usedBy.map((r) => <A key={r} to={{ mode: 'design', params: { screen: r } }} className="inline-flex h-[22px] items-center gap-1.5 rounded-sm border border-line bg-panel-2 px-1.5 text-xs hover:border-line-strong"><span className="font-mono text-2xs text-ink">{r}</span><span className="text-muted">{ctx.spec.routes[r]?.title}</span></A>)}
                  </span>
                ) : <span className="text-faint">none</span>}
              </Line>
              <Line label="Handler" last><Mono className="text-ink">{api.file}</Mono></Line>
            </dl>
          </Block>
          <Disclosure title={`View ${api.file.split('/').slice(-2).join('/')}`} meta="as this branch has it">
            <CodeBlock title={api.file} code={fileText(ctx.spec, api.file).join('\n')} lineNumbers maxHeight={320} />
          </Disclosure>

          <TryIt key={`${env.id}|${selectedId}`} be={be} id={selectedId} api={api} />
        </div>
      </div>
    </div>
  );
}

function Line({ label, children, last }: { label: string; children: React.ReactNode; last?: boolean }) {
  return (
    <div className={cn('flex min-h-8 items-center gap-3 px-3 py-1', !last && 'border-b border-line')}>
      <dt className="w-[132px] shrink-0 text-xs text-muted">{label}</dt>
      <dd className="min-w-0 flex-1 text-sm text-ink">{children}</dd>
    </div>
  );
}
function Tables({ be, names }: { be: BE; names: string[] }) {
  return (
    <span className="flex flex-wrap gap-1">
      {names.map((t) => <A key={t} to={be.to('database', { table: t })} className="inline-flex h-[22px] items-center rounded-sm border border-line bg-panel-2 px-1.5 font-mono text-2xs text-ink hover:border-line-strong">{t}</A>)}
    </span>
  );
}

function TryIt({ be, id, api }: { be: BE; id: ApiId; api: ApiSpec }) {
  const { here, env } = be;
  const { ctx, project, projectId, me } = here;
  const users = env.rows.users ?? [];
  const runs = useMemo(() => envSpec(project, env, ctx), [project, env, ctx]);
  const there = runs.api?.[id];
  const [as, setAs] = useState<string>(api.auth === 'public' ? 'none' : String(users.find((u) => u.id === me)?.id ?? users[0]?.id ?? 'none'));
  const example = useMemo(() => exampleBody(id, api, ctx.spec, env.rows), [id]); // eslint-disable-line react-hooks/exhaustive-deps
  const [body, setBody] = useState(example ? JSON.stringify(example, null, 2) : '');
  const [answer, setAnswer] = useState<{ answer: ApiAnswer; log?: string } | null>(null);
  const [bad, setBad] = useState<string | null>(null);
  useEffect(() => setAnswer(null), [as]);

  const send = () => {
    let parsed: Record<string, Json> | undefined;
    if (api.method !== 'GET') {
      try {
        const value = body.trim() ? (JSON.parse(body) as Json) : {};
        if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('not an object');
        parsed = value as Record<string, Json>;
      } catch {
        return setBad('The body is not valid JSON. It has to be an object, like {"plan": "pro"}.');
      }
    }
    setBad(null);
    const res = actions.tryApi(projectId, env.id, id, { as: as === 'none' ? null : as, ...(parsed ? { body: parsed } : {}) });
    setAnswer({ answer: res, log: getState().projects[projectId]?.envs[env.id]?.logs.at(-1)?.id });
  };
  const a = answer?.answer;

  return (
    <Block
      title="Try it"
      meta={<span className="inline-flex items-center gap-1.5">calls go to <EnvChip env={env} className="text-ink" /><Mono className="text-2xs">{env.url.replace(/^https?:\/\//, '')}</Mono></span>}
    >
      <div className="flex flex-col gap-3">
        {!there ? (
          <Banner tone="warn" title={`${envName(env)} does not have this endpoint.`}>
            It runs {short(env.commit)}, which is from before this branch added it. A call answers 404 there until the branch is {env.kind === 'preview' ? 'saved and the preview follows' : 'merged and deployed'}.
          </Banner>
        ) : env.kind !== 'local' && !deepEqual(there, api) ? (
          <Banner tone="info" title={`${envName(env)} runs another version of this handler.`}>It runs {short(env.commit)}. This branch's changes to the endpoint are not there yet.</Banner>
        ) : null}
        <div className="flex items-end gap-2">
          <label className="flex min-w-0 flex-col gap-1">
            <span className="text-xs font-medium text-muted">Signed in as</span>
            <Select aria-label="Signed in as" value={as} onChange={setAs} className="w-[250px]" options={[{ value: 'none', label: 'Signed out' }, ...users.map((u) => ({ value: String(u.id), label: String(u.name ?? u.email ?? u.id), hint: String(u.email ?? '') }))]} />
          </label>
          <div className="flex h-7 min-w-0 flex-1 items-center gap-2 rounded-sm border border-line bg-panel-2 px-2">
            <Method method={api.method} />
            <span className="min-w-0 truncate font-mono text-xs text-ink">{api.path}</span>
          </div>
          <Button variant="primary" icon={Play} onClick={send}>Send</Button>
        </div>
        {api.method !== 'GET' && (
          <label className="flex flex-col gap-1">
            <span className="text-xs font-medium text-muted">Body (JSON)</span>
            <Textarea aria-label="Body" value={body} onValueChange={setBody} minRows={4} autoGrow maxRows={12} className="font-mono text-xs" invalid={!!bad} />
            {bad && <span role="alert" className="text-2xs text-bad-ink">{bad}</span>}
          </label>
        )}
        {users.length === 0 && <p className="text-xs text-muted">{envName(env)} has no users to sign in as.</p>}

        {a && (
          <div role="status" aria-label="Answer" className="flex flex-col gap-2 border-t border-line pt-3">
            <div className="flex items-center gap-2">
              <StatusCode status={a.status} className="text-sm" />
              <span className={cn('text-sm font-medium', a.status >= 500 ? 'text-bad-ink' : a.status >= 400 ? 'text-warn-ink' : 'text-ok-ink')}>{REASON[a.status] ?? (a.status < 400 ? 'OK' : 'Refused')}</span>
              <span className="font-mono text-xs text-muted tnum">{a.ms} ms</span>
              <span className="text-xs text-muted">from {envName(env)}</span>
              <span className="flex-1" />
              <A to={be.to('logs', answer?.log ? { log: answer.log } : {})} className="text-xs font-medium text-blue-ink hover:underline">See it in Logs</A>
            </div>
            {a.error && (
              <div className="flex flex-col gap-1.5 rounded-sm border border-bad-line bg-bad-soft p-2">
                <span className="text-xs font-medium text-bad-ink">The handler threw: {a.error.message}</span>
                <pre className="m-0 overflow-x-auto font-mono text-2xs leading-[16px] text-ink scroll-thin">{a.error.stack.join('\n')}</pre>
              </div>
            )}
            <CodeBlock code={JSON.stringify(a.body, null, 2)} maxHeight={300} />
          </div>
        )}
      </div>
    </Block>
  );
}
