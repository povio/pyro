/**
 * "Add project": open a folder, clone from GitHub, or pick (or create) a Robodev project.
 * After the choice the setup steps play through (the simulator's own list of what setting a
 * project up does), then the store creates the project and it opens.
 */
import { useEffect, useMemo, useState } from 'react';
import type { ReactNode } from 'react';
import { CloudDownload, FolderOpen, Rocket } from 'lucide-react';
import { slug } from '@/model/workspace';
import type { Project } from '@/model/types';
import { SETUP_BRANCH, SETUP_STEPS, SETUP_WORKSPACE } from '@/sim/world/starter';
import type { StarterInput } from '@/sim/world/starter';
import { useStudio } from '@/store';
import * as actions from '@/store/actions';
import { go } from '@/shell/router';
import { Button, Dialog, EmptyState, Field, Input, ListRow, Progress, SearchInput, Segmented, Select, Steps, Tabs, Tag, toast } from '@/ui';
import type { Step } from '@/ui';
import { SignInDialog, useAccounts } from './Accounts';
import type { AccountKey } from './Accounts';
import { DETECTED_STACK, GITHUB_REPOS, LOCAL_FOLDERS, ROBODEV_PROJECTS, STARTERS, existing, nameFromSlug, repoFromAddress, robodevAddress } from './catalog';
import type { StarterId } from './catalog';

type Way = 'folder' | 'github' | 'robodev';
interface Setup {
  name: string;
  input: StarterInput;
  /** Where the project comes from, in one line: the one thing the shared steps cannot say. */
  from: ReactNode;
}

const mono = (text: string): ReactNode => <span className="font-mono">{text}</span>;
const STEP_MS = 620;

function Already({ project, onOpen }: { project: Project; onOpen: (p: Project) => void }) {
  return (
    <span className="flex items-center gap-2">
      <span className="text-xs text-muted">Already in Studio</span>
      <Button size="sm" onClick={() => onOpen(project)} aria-label={`Open ${project.name}`}>Open</Button>
    </span>
  );
}

export function AddProject({ onClose, defaultGroup }: { onClose: () => void; defaultGroup?: string }) {
  const projects = useStudio((s) => s.projects);
  const groups = useStudio((s) => s.groups);
  const accounts = useAccounts();

  const [way, setWay] = useState<Way>('folder');
  const [group, setGroup] = useState(defaultGroup ?? '');
  const [folder, setFolder] = useState<string | null>(null);
  const [repoQuery, setRepoQuery] = useState('');
  const [repo, setRepo] = useState<string | null>(null);
  const [address, setAddress] = useState('');
  const [addressError, setAddressError] = useState<string | undefined>();
  const [rdMode, setRdMode] = useState<'open' | 'new'>('open');
  const [rdPick, setRdPick] = useState<string | null>(null);
  const [rdName, setRdName] = useState('');
  const [starter, setStarter] = useState<StarterId>('web');
  const [signIn, setSignIn] = useState<AccountKey | null>(null);
  const [setup, setSetup] = useState<Setup | null>(null);
  const [step, setStep] = useState(0);

  const openExisting = (p: Project) => {
    onClose();
    go({ project: p.id, mode: 'overview', sub: [], params: {} });
  };
  const withGroup = (input: StarterInput): StarterInput => (group ? { ...input, group } : input);

  // ── the setup list plays, then the project opens
  useEffect(() => {
    if (!setup) return;
    const done = step >= SETUP_STEPS.length;
    const timer = window.setTimeout(() => {
      if (!done) return setStep(step + 1);
      const id = actions.addProject(setup.input);
      onClose();
      // The project opens where its setup is: Studio's files are saved on their own branch, not on main.
      go({ project: id, w: SETUP_WORKSPACE, mode: 'design', sub: [], params: {} });
      toast(`${setup.name} is in Studio.`, { tone: 'ok', description: `Studio's setup is saved on ${SETUP_BRANCH}, not on main. Share it for review; Sign off puts it on main for the whole team.` });
    }, done ? 520 : STEP_MS);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [setup, step]);
  const begin = (next: Setup) => {
    setStep(0);
    setSetup(next);
  };

  // ── the three ways
  const repos = useMemo(() => {
    const q = repoQuery.trim().toLowerCase();
    return GITHUB_REPOS.filter((r) => !q || r.repo.toLowerCase().includes(q) || r.about.toLowerCase().includes(q));
  }, [repoQuery]);
  const typedRepo = address.trim() ? repoFromAddress(address) : null;
  const cloneRepo = address.trim() ? typedRepo : repo;
  const rdTaken = rdName.trim() ? existing(projects, { name: rdName }) : undefined;

  const startFolder = () => {
    const f = LOCAL_FOLDERS.find((x) => x.path === folder);
    if (!f) return;
    begin({
      name: f.name,
      input: withGroup({ name: f.name, source: 'folder', repo: f.remote }),
      from: <>Opening {mono(f.path)}, a repository with the remote {mono(f.remote)}.</>,
    });
  };
  const startClone = () => {
    if (address.trim() && !typedRepo) return setAddressError('That is not a GitHub repository address. It looks like github.com/povio/client-portal.');
    if (!cloneRepo) return;
    const already = existing(projects, { repo: cloneRepo });
    if (already) return setAddressError(`${cloneRepo} is already in Studio as ${already.name}.`);
    const name = nameFromSlug(cloneRepo.split('/')[1]!);
    begin({
      name,
      input: withGroup({ name, source: 'github', repo: cloneRepo }),
      from: <>Cloning {mono(cloneRepo)} into {mono(`~/Povio/${slug(name)}`)}.</>,
    });
  };
  const startRobodev = () => {
    const create = rdMode === 'new';
    const name = create ? rdName.trim().replace(/\s+/g, ' ') : rdPick;
    if (!name || (create && rdTaken)) return;
    const kind = STARTERS.find((s) => s.value === starter)!;
    begin({
      name,
      input: withGroup({ name, source: 'robodev', robodev: true }),
      from: create
        ? <>Creating the Robodev Lite project {mono(robodevAddress(name))} from the starter "{kind.label}", then cloning its repository into {mono(`~/Povio/${slug(name)}`)}.</>
        : <>Cloning the repository of the Robodev project {mono(robodevAddress(name))} into {mono(`~/Povio/${slug(name)}`)}.</>,
    });
  };

  // ── drawing
  if (setup) {
    const total = SETUP_STEPS.length;
    // The detail of a step shows once it is reached, so the list reads as it happens.
    const steps: Step[] = SETUP_STEPS.map((s, i) => ({ label: s.title, detail: i <= step ? s.detail : undefined, status: i < step ? 'done' : i === step ? 'running' : 'todo' }));
    return (
      <Dialog
        open
        dismissable={false}
        onClose={() => setSetup(null)}
        size="md"
        title={`Setting up ${setup.name}`}
        description={setup.from}
        footerStart={step >= total ? 'Opening the project' : `Step ${Math.min(step + 1, total)} of ${total}`}
        footer={<Button variant="ghost" disabled={step >= total} onClick={() => setSetup(null)}>Stop</Button>}
      >
        <div className="flex flex-col gap-3.5 pt-1">
          <Progress value={step} max={total} tone="accent" label={`Setting up ${setup.name}`} />
          <Steps steps={steps} compact />
        </div>
      </Dialog>
    );
  }

  const canGo = way === 'folder' ? !!folder : way === 'github' ? accounts.github.signedIn && (!!address.trim() || !!repo) : accounts.robodev.signedIn && (rdMode === 'new' ? !!rdName.trim() && !rdTaken : !!rdPick);
  const goLabel = way === 'folder' ? 'Open folder' : way === 'github' ? 'Clone and open' : rdMode === 'new' ? 'Create and open' : 'Open project';
  const start = way === 'folder' ? startFolder : way === 'github' ? startClone : startRobodev;
  const listBox = 'flex max-h-[228px] flex-col gap-0.5 overflow-auto rounded-md border border-line p-1 scroll-thin';

  return (
    <>
      <Dialog
        open
        onClose={onClose}
        size="lg"
        title="Add project"
        description="A project is an app's repository. Studio works on a copy on this machine and leaves the default branch read-only."
        footerStart={
          <span className="flex items-center gap-2">
            <span id="add-project-group">Add to group</span>
            <Select
              size="sm"
              aria-labelledby="add-project-group"
              value={group}
              onChange={setGroup}
              options={[{ value: '', label: 'No group' }, ...groups.map((g) => ({ value: g, label: g }))]}
              className="w-40"
            />
          </span>
        }
        footer={
          <>
            <Button variant="ghost" onClick={onClose}>Cancel</Button>
            <Button variant="primary" disabled={!canGo} onClick={start}>{goLabel}</Button>
          </>
        }
      >
        <Tabs
          aria-label="Where the project comes from"
          value={way}
          onChange={setWay}
          items={[
            { value: 'folder', label: 'Open folder', icon: FolderOpen },
            { value: 'github', label: 'Clone from GitHub', icon: CloudDownload },
            { value: 'robodev', label: 'Robodev project', icon: Rocket },
          ]}
        />
        <div className="flex min-h-[292px] flex-col gap-3 pt-3.5">
          {way === 'folder' && (
            <>
              <p className="text-sm text-muted">Pick a repository that is already on this machine. Studio detects its stack and sets it up.</p>
              <div className={listBox} role="group" aria-label="Folders on this machine">
                {LOCAL_FOLDERS.map((f) => {
                  const already = existing(projects, { repo: f.remote, name: f.name });
                  return (
                    <ListRow
                      key={f.path}
                      icon={FolderOpen}
                      title={<span className="font-mono text-xs">{f.path}</span>}
                      description={`${DETECTED_STACK.join(' · ')} · remote ${f.remote}`}
                      aria-label={f.path}
                      selected={folder === f.path}
                      onClick={already ? undefined : () => setFolder(f.path)}
                      trailing={already ? <Already project={already} onOpen={openExisting} /> : undefined}
                    />
                  );
                })}
              </div>
              <p className="text-xs text-faint">In the desktop app this is the system folder picker. The prototype lists a few folders instead.</p>
            </>
          )}

          {way === 'github' &&
            (accounts.github.signedIn ? (
              <>
                <div className="flex items-center gap-2">
                  <SearchInput value={repoQuery} onValueChange={setRepoQuery} placeholder="Search repositories" className="flex-1" />
                  <span className="shrink-0 text-xs text-muted">Signed in{accounts.github.user ? <> as <span className="font-mono">{accounts.github.user}</span></> : ''} through the GitHub CLI</span>
                </div>
                <div className={listBox} role="group" aria-label="Repositories">
                  {repos.map((r) => {
                    const already = existing(projects, { repo: r.repo });
                    return (
                      <ListRow
                        key={r.repo}
                        icon={CloudDownload}
                        title={<span className="font-mono text-xs">{r.repo}</span>}
                        description={r.about}
                        aria-label={r.repo}
                        selected={!address.trim() && repo === r.repo}
                        onClick={already ? undefined : () => { setRepo(r.repo); setAddress(''); setAddressError(undefined); }}
                        trailing={already ? <Already project={already} onOpen={openExisting} /> : undefined}
                      />
                    );
                  })}
                  {!repos.length && <div className="px-2 py-6 text-center text-sm text-muted">No repository matches "{repoQuery}".</div>}
                </div>
                <Field label="Or paste a repository address" error={addressError} hint={cloneRepo ? <>Clones to <span className="font-mono">~/Povio/{slug(nameFromSlug(cloneRepo.split('/')[1]!))}</span></> : undefined}>
                  <Input
                    mono
                    placeholder="github.com/povio/client-portal"
                    value={address}
                    onValueChange={(v) => { setAddress(v); setAddressError(undefined); }}
                    onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); startClone(); } }}
                  />
                </Field>
              </>
            ) : (
              <EmptyState icon={CloudDownload} title="Sign in to GitHub first" text="Studio signs in through the GitHub CLI, once. After that it lists your repositories here." action={<Button variant="primary" onClick={() => setSignIn('github')}>Sign in to GitHub</Button>} />
            ))}

          {way === 'robodev' &&
            (accounts.robodev.signedIn ? (
              <>
                <Segmented
                  aria-label="Open or create"
                  value={rdMode}
                  onChange={setRdMode}
                  options={[{ value: 'open', label: 'Open an existing project' }, { value: 'new', label: 'Create a Robodev Lite project' }]}
                  className="self-start"
                />
                {rdMode === 'open' ? (
                  <div className={listBox} role="group" aria-label="Robodev projects">
                    {ROBODEV_PROJECTS.map((r) => {
                      const already = existing(projects, { name: r.name });
                      return (
                        <ListRow
                          key={r.name}
                          icon={Rocket}
                          title={r.name}
                          description={<span className="font-mono">{robodevAddress(r.name)}</span>}
                          aria-label={r.name}
                          selected={rdPick === r.name}
                          onClick={already ? undefined : () => setRdPick(r.name)}
                          trailing={already ? <Already project={already} onOpen={openExisting} /> : <Tag>{r.kind}</Tag>}
                        />
                      );
                    })}
                  </div>
                ) : (
                  <div className="flex flex-col gap-3">
                    <Field label="Name" error={rdTaken ? `${rdTaken.name} is already in Studio.` : undefined} hint={<>Its address will be <span className="font-mono">{robodevAddress(rdName)}</span></>}>
                      <Input data-autofocus="" placeholder="Spring campaign" value={rdName} maxLength={40} onValueChange={setRdName} onKeyDown={(event) => { if (event.key === 'Enter' && canGo) { event.preventDefault(); startRobodev(); } }} />
                    </Field>
                    <Field label="Starter" hint={STARTERS.find((s) => s.value === starter)!.detail}>
                      <Segmented value={starter} onChange={setStarter} options={STARTERS.map((s) => ({ value: s.value, label: s.label }))} className="self-start" />
                    </Field>
                    <p className="text-xs text-muted">Robodev creates the project and its repository. Studio clones it, and every Share also gets a preview there.</p>
                  </div>
                )}
              </>
            ) : (
              <EmptyState icon={Rocket} title="Sign in to Robodev first" text="Robodev hosts the backend and the previews. Sign in with your Povio account to see your projects." action={<Button variant="primary" onClick={() => setSignIn('robodev')}>Sign in to Robodev</Button>} />
            ))}
        </div>
      </Dialog>
      <SignInDialog account={signIn} onClose={() => setSignIn(null)} />
    </>
  );
}
