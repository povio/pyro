/**
 * Settings: secrets (names only), sign-in methods, members, and "Sign in as".
 * Nothing here is sent to Robodev in the demo: each control says which CLI command it stands for.
 */
import { useState } from 'react';
import { Check, KeyRound, Link2, Minus } from 'lucide-react';
import type { EnvKind } from '@/model/types';
import { Avatar, Badge, Banner, Button, Dialog, Select, Switch, Tabs, cn, toast } from '@/ui';
import type { BE } from './be';
import { ENV_TONE, envFlag, envName, when } from './lib';
import { Block, Cli, CopyButton, Mono, Page } from './parts';

type Tab = 'secrets' | 'sign-in' | 'members' | 'sign-in-as';
const TABS: Tab[] = ['secrets', 'sign-in', 'members', 'sign-in-as'];
const KINDS: EnvKind[] = ['local', 'preview', 'staging', 'production'];
const KIND_LABEL: Record<EnvKind, string> = { local: 'Local', preview: 'Previews', staging: 'Staging', production: 'Production' };
const slugOf = (method: string): string => method.toLowerCase().replace(/ and /g, '-').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');

export function Settings({ be }: { be: BE }) {
  const { here, env } = be;
  const { project, route, me } = here;
  const tab: Tab = (TABS as string[]).includes(route.params.tab ?? '') ? (route.params.tab as Tab) : 'secrets';
  const [secret, setSecret] = useState<string | null>(null);
  // Sign-in switches are not sent anywhere in the demo: what you flipped is kept for this visit only.
  const [flipped, setFlipped] = useState<Record<string, boolean>>({});
  const [asUser, setAsUser] = useState<string | null>(null);
  const [link, setLink] = useState<{ user: string; env: string; url: string } | null>(null);
  const users = env.rows.users ?? [];
  const name = envName(env);

  return (
    <>
      <div className="flex h-9 shrink-0 items-end border-b border-line bg-panel px-4">
        <Tabs aria-label="Settings" size="sm" className="border-b-0" value={tab} onChange={(t) => be.nav('settings', { tab: t === 'secrets' ? undefined : t })} items={[{ value: 'secrets', label: 'Secrets', count: project.backend.secrets.length }, { value: 'sign-in', label: 'Sign-in methods' }, { value: 'members', label: 'Members', count: project.people.length }, { value: 'sign-in-as', label: 'Sign in as' }]} />
      </div>
      <Page className="max-w-[880px]">
        {tab === 'secrets' && (
          <>
            <Banner tone="info" icon={KeyRound} title="Values are never shown in Studio.">Studio lists the names and where each one is set. A value is set from a terminal and cannot be read back.</Banner>
            <Block title="Secrets" meta={`of the Robodev project ${project.backend.name}`} flush>
              <table aria-label="Secrets" className="w-full border-separate border-spacing-0 text-sm">
                <thead>
                  <tr>
                    <th scope="col" className="h-7 border-b border-line bg-panel-2 px-3 text-left text-xs font-medium text-muted">Name</th>
                    {KINDS.map((k) => <th key={k} scope="col" className="h-7 w-[88px] border-b border-line bg-panel-2 px-2 text-center text-xs font-medium text-muted"><span className="inline-flex items-center gap-1.5"><span className={cn('size-1.5 rounded-full', { ok: 'bg-ok', violet: 'bg-violet', warn: 'bg-warn', bad: 'bg-bad' }[ENV_TONE[k] as 'ok' | 'violet' | 'warn' | 'bad'])} aria-hidden />{KIND_LABEL[k]}</span></th>)}
                    <th scope="col" className="h-7 w-[118px] border-b border-line bg-panel-2 px-2 text-left text-xs font-medium text-muted">Updated</th>
                    <th scope="col" className="h-7 w-[104px] border-b border-line bg-panel-2" />
                  </tr>
                </thead>
                <tbody>
                  {project.backend.secrets.map((s, i) => {
                    const cell = cn('h-9 px-3', i < project.backend.secrets.length - 1 && 'border-b border-line');
                    return (
                      <tr key={s.name}>
                        <td className={cell}><Mono className="font-medium text-ink">{s.name}</Mono></td>
                        {KINDS.map((k) => (
                          <td key={k} className={cn(cell, 'px-2 text-center', k === env.kind && 'bg-blue-soft/50')}>
                            {s.envs.includes(k) ? <Check className="mx-auto size-3.5 text-ok-ink" aria-label="set" /> : <Minus className="mx-auto size-3.5 text-faint" aria-label="not set" />}
                          </td>
                        ))}
                        <td className={cn(cell, 'px-2 text-xs text-muted')}>{when(s.updatedAt)}</td>
                        <td className={cn(cell, 'px-2 text-right')}><Button size="sm" onClick={() => setSecret(s.name)}>Set a value</Button></td>
                      </tr>
                    );
                  })}
                  {project.backend.secrets.length === 0 && <tr><td colSpan={7} className="px-3 py-6 text-center text-sm text-muted">No secrets yet.</td></tr>}
                </tbody>
              </table>
            </Block>
            <p className="text-xs text-muted">The highlighted column is the kind of environment you are looking at: <span className="font-medium text-ink">{name}</span>.</p>
            <Cli lines={[`robodev secret list${envFlag(env)}`, `robodev secret set NAME${envFlag(env)}`]} className="max-w-[420px]" />
          </>
        )}

        {tab === 'sign-in' && (
          <>
            <p className="text-sm text-muted">How people sign in to the app. These are settings of the Robodev project, the same for every branch.</p>
            <Block title="Sign-in methods" flush>
              {project.backend.signIn.map((m, i) => {
                const on = flipped[m.method] ?? m.enabled;
                return (
                  <div key={m.method} className={cn('flex h-10 items-center gap-3 px-3', i > 0 && 'border-t border-line')}>
                    <span className="min-w-0 flex-1 text-sm font-medium text-ink">{m.method}</span>
                    {flipped[m.method] !== undefined && flipped[m.method] !== m.enabled && <Badge tone="warn">not sent</Badge>}
                    <span className="w-[32px] text-xs text-muted">{on ? 'On' : 'Off'}</span>
                    <Switch
                      aria-label={m.method}
                      checked={on}
                      onChange={(v) => {
                        setFlipped({ ...flipped, [m.method]: v });
                        toast(`Would run: robodev auth ${v ? 'enable' : 'disable'} ${slugOf(m.method)}`, { tone: 'info', description: 'Simulated. Nothing was sent to Robodev.' });
                      }}
                    />
                  </div>
                );
              })}
            </Block>
            {project.backend.signIn.every((m) => !(flipped[m.method] ?? m.enabled)) && <Banner tone="bad" title="Every sign-in method is off.">Nobody could sign in to the app.</Banner>}
            <Cli lines={['robodev auth list', 'robodev auth enable <method>']} className="max-w-[420px]" />
          </>
        )}

        {tab === 'members' && (
          <>
            <p className="text-sm text-muted">The people of this project. Roles apply to every environment; only an owner deploys to production or restores a backup there.</p>
            <Block title="Members" meta={`${project.people.length} people`} flush>
              {project.people.map((p, i) => (
                <div key={p.id} className={cn('flex h-10 items-center gap-3 px-3', i > 0 && 'border-t border-line')}>
                  <Avatar name={p.name} color={p.color} size="md" />
                  <span className="min-w-0 flex-1 truncate text-sm font-medium text-ink">{p.name}{p.id === me && <span className="ml-1.5 font-normal text-muted">you</span>}</span>
                  <Badge>{p.role}</Badge>
                </div>
              ))}
            </Block>
            <Cli lines={['robodev members list', 'robodev members add <email> --role developer']} className="max-w-[420px]" />
          </>
        )}

        {tab === 'sign-in-as' && (
          <>
            <p className="text-sm text-muted">Open the app as one of the users in <span className="font-medium text-ink">{name}</span>, without their password. The users are the rows of its <Mono>users</Mono> table.</p>
            {!env.writable ? (
              <Banner tone="warn" title={`Sign in as works on Local and previews.`} action={be.envs.find((e) => e.writable) ? <Button size="sm" onClick={() => be.setEnv(be.envs.find((e) => e.writable)!.id)}>Switch to {envName(be.envs.find((e) => e.writable)!)}</Button> : undefined}>
                On {name} a sign-in link goes to the person's own email, not to you.
              </Banner>
            ) : users.length === 0 ? (
              <Banner tone="info">{name} has no users yet.</Banner>
            ) : (
              <Block title={`Users in ${name}`} meta={`${users.length} rows`}>
                <div className="flex items-end gap-2">
                  <label className="flex min-w-0 flex-col gap-1">
                    <span className="text-xs font-medium text-muted">User</span>
                    <Select aria-label="User" className="w-[300px]" value={asUser ?? String(users[0]!.id)} onChange={setAsUser} options={users.map((u) => ({ value: String(u.id), label: String(u.name ?? u.email), hint: String(u.email ?? '') }))} />
                  </label>
                  <Button
                    variant="primary"
                    icon={Link2}
                    onClick={() => {
                      const u = users.find((x) => String(x.id) === (asUser ?? String(users[0]!.id)))!;
                      const token = Array.from({ length: 24 }, () => Math.floor(Math.random() * 16).toString(16)).join('');
                      setLink({ user: String(u.email ?? u.id), env: env.id, url: `${env.url}/auth/magic?token=${token}` });
                    }}
                  >
                    Create a sign-in link
                  </Button>
                </div>
                {link && link.env === env.id && (
                  <div className="mt-3 flex flex-col gap-1.5 border-t border-line pt-3">
                    <span className="text-xs text-muted">Sign-in link for <span className="font-medium text-ink">{link.user}</span> in {name}. Works once.</span>
                    <div className="flex items-center gap-1 rounded-sm border border-line bg-panel-2 px-2 py-1">
                      <span aria-label="Sign-in link" className="min-w-0 flex-1 break-all font-mono text-xs text-ink">{link.url}</span>
                      <CopyButton text={link.url} label="Copy the sign-in link" />
                    </div>
                    <span className="text-2xs text-muted">Simulated: the demo has no real app behind this address, so the link opens nothing.</span>
                  </div>
                )}
              </Block>
            )}
            <Cli lines={[`robodev magic-link <email>${envFlag(env)}`]} className="max-w-[420px]" />
          </>
        )}
      </Page>

      <Dialog open={!!secret} onClose={() => setSecret(null)} size="sm" title={<>Set a value for <Mono className="text-sm">{secret}</Mono></>} footer={<Button variant="primary" onClick={() => setSecret(null)}>Done</Button>}>
        <div className="flex flex-col gap-2.5 text-sm text-muted">
          <p>A secret's value is set with the Robodev CLI. It asks for the value in the terminal, sends it once, and it is never shown again: not here, not anywhere in Studio.</p>
          <Cli lines={KINDS.filter((k) => k !== 'local').map((k) => `robodev secret set ${secret} --env ${k === 'preview' ? (be.preview?.name ?? 'pr-<number>') : k}`)} />
          <p>For Local, put it in <Mono className="text-ink">.env.local</Mono> of the worktree. That file is not committed.</p>
        </div>
      </Dialog>
    </>
  );
}
