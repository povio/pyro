/**
 * The accounts Studio works through, and how each one is signed in:
 * GitHub through the `gh` CLI (a device code), Claude Code and Codex through their own CLIs,
 * Robodev and Povio Boards in the browser. Every flow here is simulated and says so.
 *
 * The accounts are the store's: signing in or out here changes them for the whole app (who can
 * start work, what "Add project" can list).
 */
import { useEffect, useRef, useState } from 'react';
import { Copy, LogOut } from 'lucide-react';
import type { Accounts } from '@/model/types';
import { getState, useStudio } from '@/store';
import { setAccount } from '@/store/actions';
import { Banner, Button, Dialog, Menu, StatusDot, Steps, copyText, toast } from '@/ui';
import type { Step } from '@/ui';

export type AccountKey = keyof Accounts;
interface AccountInfo {
  key: AccountKey;
  label: string;
  how: 'gh' | 'cli' | 'browser';
  /** How the signed-in state reads. */
  via: string;
  command?: string;
}
export const ACCOUNTS: AccountInfo[] = [
  { key: 'github', label: 'GitHub', how: 'gh', via: 'through the GitHub CLI', command: 'gh auth login' },
  { key: 'claude', label: 'Claude Code', how: 'cli', via: 'through the Claude Code CLI', command: 'claude login' },
  { key: 'codex', label: 'Codex', how: 'cli', via: 'through the Codex CLI', command: 'codex login' },
  { key: 'robodev', label: 'Robodev', how: 'browser', via: 'with your Povio account' },
  { key: 'boards', label: 'Boards', how: 'browser', via: 'with your Povio account' },
];

/** Each account as the store has it. */
export const useAccounts = (): Accounts => useStudio((s) => s.accounts);

const SIMULATED = 'This prototype simulates the sign-in. Nothing leaves this page.';
const DEVICE_CODE = 'WDJB-MJHT';

export function SignInDialog({ account, onClose, onDone }: { account: AccountKey | null; onClose: () => void; onDone?: (key: AccountKey) => void }) {
  const info = ACCOUNTS.find((a) => a.key === account);
  const [stage, setStage] = useState<'start' | 'checking'>('start');
  const timer = useRef<number | null>(null);
  useEffect(() => {
    setStage('start');
    return () => {
      if (timer.current != null) window.clearTimeout(timer.current);
      timer.current = null;
    };
  }, [account]);
  if (!info) return null;

  const finish = () => {
    setStage('checking');
    timer.current = window.setTimeout(() => {
      timer.current = null;
      setAccount(info.key, true);
      // The store knows who the GitHub CLI is signed in as.
      const user = info.key === 'github' ? getState().accounts.github.user : undefined;
      toast(user ? `Signed in to GitHub as ${user}.` : `Signed in to ${info.label}.`, { tone: 'ok' });
      onDone?.(info.key);
      onClose();
    }, 900);
  };
  const checking = stage === 'checking';
  const steps: Step[] =
    info.how === 'gh'
      ? [
          { label: 'GitHub CLI found', status: 'done', detail: <span className="font-mono">{info.command}</span> },
          { label: 'Enter the code at github.com/login/device', status: checking ? 'done' : 'running', detail: 'Approve Pyro Studio for your repositories.' },
          { label: 'Studio is signed in', status: checking ? 'running' : 'todo' },
        ]
      : info.how === 'cli'
        ? [
            { label: `${info.label} CLI found on this machine`, status: 'done' },
            { label: 'Sign in through the CLI', status: checking ? 'done' : 'running', detail: <>Run <span className="font-mono">{info.command}</span> in a terminal. Studio uses that sign-in and keeps no key of its own.</> },
            { label: 'Studio sees the sign-in', status: checking ? 'running' : 'todo' },
          ]
        : [
            { label: 'Sign in with your Povio account in the browser', status: checking ? 'done' : 'running', detail: 'Studio opens the Povio sign-in page.' },
            { label: 'Come back to Studio', status: checking ? 'running' : 'todo', detail: info.key === 'boards' ? 'Tickets and their state come from Povio Boards.' : 'Previews, staging and production come from Robodev.' },
          ];
  const action = info.how === 'gh' ? 'I have entered the code' : info.how === 'cli' ? 'Check again' : 'Open the sign-in page';
  return (
    <Dialog
      open
      onClose={onClose}
      size="sm"
      title={`Sign in to ${info.label === 'Boards' ? 'Povio Boards' : info.label}`}
      description={info.how === 'gh' ? 'Studio signs in through the GitHub CLI, so the same sign-in works in your terminal.' : info.how === 'cli' ? `Studio works through the ${info.label} CLI on this machine.` : 'One Povio sign-in, in your browser.'}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button variant="primary" loading={checking} onClick={finish} data-autofocus="">{checking ? 'Checking' : action}</Button>
        </>
      }
    >
      <div className="flex flex-col gap-3">
        {info.how === 'gh' && (
          <div className="flex items-center gap-2 rounded-md border border-dashed border-line-strong bg-panel-2 px-3 py-2.5">
            <span className="flex-1 text-center font-mono text-xl font-semibold tracking-[0.14em] text-ink" aria-label={`Device code ${DEVICE_CODE}`}>{DEVICE_CODE}</span>
            <Button size="sm" icon={Copy} onClick={() => void copyText(DEVICE_CODE).then(() => toast('Code copied.'))}>Copy code</Button>
          </div>
        )}
        <Steps steps={steps} compact />
        <Banner tone="info">{SIMULATED}</Banner>
      </div>
    </Dialog>
  );
}

/** The accounts strip of the projects home: each account signed in, or a "Sign in" that walks its flow. */
export function AccountStrip() {
  const accounts = useAccounts();
  const [signIn, setSignIn] = useState<AccountKey | null>(null);
  const signOut = (a: AccountInfo) => {
    setAccount(a.key, false);
    toast(`Signed out of ${a.label}.`);
  };
  return (
    <div className="flex shrink-0 items-center gap-0.5" role="group" aria-label="Accounts">
      {ACCOUNTS.map((a) => {
        const state: { signedIn: boolean; user?: string } = accounts[a.key];
        if (!state.signedIn) {
          return (
            <Button key={a.key} size="sm" variant="ghost" aria-label={`Sign in to ${a.label}`} onClick={() => setSignIn(a.key)} className="gap-1.5 px-1.5 font-normal">
              <StatusDot hollow />
              <span className="text-muted">{a.label}</span>
              <span className="font-medium text-blue-ink">Sign in</span>
            </Button>
          );
        }
        return (
          <Menu
            key={a.key}
            placement="bottom-end"
            aria-label={`${a.label} account`}
            trigger={
              <Button size="sm" variant="ghost" aria-label={`${a.label}, signed in`} className="gap-1.5 px-1.5 font-normal">
                <StatusDot tone="ok" />
                <span>{a.label}</span>
              </Button>
            }
            items={[
              { type: 'section', label: `Signed in ${state.user ? `as ${state.user} ` : ''}${a.via}` },
              { label: 'Sign out', icon: LogOut, onSelect: () => signOut(a) },
            ]}
          />
        );
      })}
      <SignInDialog account={signIn} onClose={() => setSignIn(null)} />
    </div>
  );
}
