/**
 * What "Add project" can find outside Studio in this prototype: folders on this machine, GitHub
 * repositories and Robodev projects. They are a stand-in for the file picker, `gh repo list` and
 * the Robodev API. None of them is a fact about a project that is open: once one is added, the
 * store's starter project is the truth.
 */
import { slug } from '@/model/workspace';
import type { Project } from '@/model/types';

/** The stack Studio detects in a new project (what the store's starter project has). */
export const DETECTED_STACK = ['React', 'Vite', 'Tailwind', 'Povio UI'];

export interface LocalFolder {
  name: string;
  path: string;
  remote: string;
}
export const LOCAL_FOLDERS: LocalFolder[] = [
  { name: 'Harbor booking', path: '~/Povio/harbor-booking', remote: 'povio/harbor-booking' },
  { name: 'Client portal', path: '~/Povio/client-portal', remote: 'povio/client-portal' },
  { name: 'Field notes', path: '~/Povio/field-notes', remote: 'povio/field-notes' },
  { name: 'Acme web', path: '~/Povio/acme-web', remote: 'povio/acme-web' },
];

export interface GithubRepo {
  repo: string;
  about: string;
}
export const GITHUB_REPOS: GithubRepo[] = [
  { repo: 'povio/acme-web', about: 'Acme web app' },
  { repo: 'povio/harbor-booking', about: 'Booking site for Harbor' },
  { repo: 'povio/client-portal', about: 'Portal for client projects' },
  { repo: 'povio/event-signup', about: 'Sign-up pages for events' },
  { repo: 'povio/field-notes', about: 'Notes from the field team' },
  { repo: 'povio/status-page', about: 'Public status page' },
];

export interface RobodevProject {
  name: string;
  kind: 'Robodev' | 'Robodev Lite';
}
export const ROBODEV_PROJECTS: RobodevProject[] = [
  { name: 'Acme dashboard', kind: 'Robodev' },
  { name: 'Status page', kind: 'Robodev Lite' },
  { name: 'Event signup', kind: 'Robodev Lite' },
  { name: 'Team handbook', kind: 'Robodev Lite' },
];
export const robodevAddress = (name: string): string => `${slug(name) || 'new-project'}.robodev.povio.dev`;

export const STARTERS = [
  { value: 'web', label: 'Web app', detail: 'A Home screen, ready to grow' },
  { value: 'web-sign-in', label: 'Web app with sign-in', detail: 'The same, with email sign-in set up' },
] as const;
export type StarterId = (typeof STARTERS)[number]['value'];

/** "harbor-booking" → "Harbor booking". */
export const nameFromSlug = (s: string): string => {
  const words = s.replace(/\.git$/, '').replace(/[-_]+/g, ' ').trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : '';
};

/** "github.com/povio/client-portal", "https://github.com/povio/client-portal.git", "povio/client-portal" → "povio/client-portal". */
export function repoFromAddress(text: string): string | null {
  const m = /^(?:(?:https?:\/\/)?(?:www\.)?github\.com\/|git@github\.com:)?([A-Za-z0-9][A-Za-z0-9-]*)\/([A-Za-z0-9._-]+?)(?:\.git)?\/?$/.exec(text.trim());
  return m ? `${m[1]}/${m[2]}` : null;
}

/** The project already in Studio for a repository or a name, if any. */
export function existing(projects: Record<string, Project>, by: { repo?: string; name?: string }): Project | undefined {
  return Object.values(projects).find((p) => (by.repo && p.repo.toLowerCase() === by.repo.toLowerCase()) || (by.name && p.id === slug(by.name)));
}
