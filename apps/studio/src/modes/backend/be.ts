/** What every Backend section gets: where you are (the branch) and what you are looking at (the environment). */
import type { Environment } from '@/model/types';
import type { Here } from '@/shell/here';
import type { To } from '@/shell/router';
import type { Section } from './lib';

export interface BE {
  here: Here;
  /** The environments of this workspace, in order: Local, its preview, staging, production. */
  envs: Environment[];
  /** The environment being looked at. */
  env: Environment;
  /** This workspace's own database, when you have the branch checked out. */
  local?: Environment;
  /** The preview of this branch's pull request, when it has one. */
  preview?: Environment;
  /** An address inside Backend that keeps the chosen environment. For <A to>. */
  to: (section: Section, params?: Record<string, string | undefined>) => To;
  nav: (section: Section, params?: Record<string, string | undefined>) => void;
  setEnv: (id: string) => void;
}
