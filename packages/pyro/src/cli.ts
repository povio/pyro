#!/usr/bin/env node
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { resolveBinary } from './binary.js';

/** The commands of this package, after the browser binary's own in `pyro --help`. */
const PACKAGE_COMMANDS = `
commands of the npm package:
  open, snapshot, click, fill, screenshot, pdf, close, ...
                               stateful CLI for AI agents (agent-browser UX):
                               see \`pyro open --help\`
  mcp [options]                MCP server for AI agents (Claude Code, Cursor, Codex, ...):
                               see \`pyro mcp --help\`
  profile <command> [options]  stored identities for agents, signed in by a person:
                               login, list, show, delete (see \`pyro profile --help\`)
  video <script.json> [opts]   render narrated FHD/4K walkthrough MP4 from a JSON script
                               (see \`pyro video --help\`)
  audit [options] <url>        full-app smoke, layout, a11y, lighthouse-lite & explorer
                               (see \`pyro audit --help\`)
  run [options]                Playwright-style test runner (needs Bun)
  e2e [options]                one-process runner for @povio/pyro/e2e specs (needs Bun)
`;

const AGENT_CLI_LEADING_VALUE_FLAGS = new Set([
  '-s',
  '--session',
  '--ws',
  '--viewport',
  '--device-scale-factor',
  '--user-agent',
  '--proxy',
  '--timeout-action',
  '--timeout-navigation',
  '--profile-dir',
  '--profile',
  '--allowed-origins',
  '--blocked-origins',
  '--output-dir',
  '--idle-timeout',
]);

function firstSubcommand(argv: string[]): string | undefined {
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--') return argv[i + 1];
    if (AGENT_CLI_LEADING_VALUE_FLAGS.has(arg)) {
      i++;
      continue;
    }
    if (arg.startsWith('-')) continue;
    return arg;
  }
  return undefined;
}

// Internal background daemon for the stateful agent CLI.
if (process.argv[2] === '__agent-daemon') {
  const { runDaemon } = await import('./agent-cli/daemon.js');
  process.exit(await runDaemon(process.argv[3] ?? ''));
}
// Stateful agent CLI (`pyro open`, `pyro snapshot`, `pyro click`, `pyro fill`, `pyro pdf`, ...).
const leadingCmd = firstSubcommand(process.argv.slice(2));
if (leadingCmd) {
  const { AGENT_CLI_COMMANDS, main } = await import('./agent-cli/cli.js');
  if (AGENT_CLI_COMMANDS.has(leadingCmd)) {
    process.exit(await main(process.argv.slice(2)));
  }
}
// `pyro mcp`: the MCP server for AI agents (Node or Bun). It ends the
// process when its client goes away: the browser's connection would keep it.
if (process.argv[2] === 'mcp') {
  const { main } = await import('./mcp/cli.js');
  process.exit(await main(process.argv.slice(3)));
}
// `pyro profile`: stored identities for agents, signed in by a person (Node or Bun).
// In-session `profile load` / `profile save` delegate to the native Rust CLI daemon.
if (process.argv[2] === 'profile' && !['load', 'save'].includes(process.argv[3] ?? '')) {
  const { main } = await import('./profile/cli.js');
  process.exit(await main(process.argv.slice(3)));
}
// `pyro video`: scripted walkthrough MP4 renderer (Node or Bun).
if (process.argv[2] === 'video') {
  const { main } = await import('./video/cli.js');
  process.exit(await main(process.argv.slice(3)));
}
// `pyro audit`: full-app smoke, responsive layout, a11y, lighthouse-lite & explorer (Node or Bun).
if (process.argv[2] === 'audit') {
  const { main } = await import('./audit/cli.js');
  process.exit(await main(process.argv.slice(3)));
}
// `pyro run`: the Playwright-style test runner, and `pyro
// e2e`: the one-process executor of @povio/pyro/e2e specs (both run on Bun).
if (process.argv[2] === 'run' || process.argv[2] === 'e2e') {
  if ((globalThis as { Bun?: unknown }).Bun) {
    if (process.argv[2] === 'e2e') {
      const { cli } = await import('./e2e/cli.js');
      process.exitCode = await cli(process.argv.slice(3));
    } else {
      const { main } = await import('./wright/cli.js');
      process.exitCode = await main(process.argv.slice(3));
    }
  } else {
    const child = spawn('bun', [fileURLToPath(import.meta.url), ...process.argv.slice(2)], { stdio: 'inherit' });
    child.once('error', () => {
      console.error(`pyro ${process.argv[2]}: needs Bun (https://bun.sh) on PATH`);
      process.exitCode = 1;
    });
    child.once('exit', (code) => (process.exitCode = code ?? 1));
  }
} else try {
  const help = process.argv.length === 2 || ['help', '--help', '-h'].includes(process.argv[2]);
  const child = spawn(resolveBinary(), process.argv.slice(2), { stdio: 'inherit' });
  const signals = ['SIGINT', 'SIGTERM', 'SIGHUP'] as const;
  const forward = (signal: NodeJS.Signals) => { child.kill(signal); };
  for (const signal of signals) process.on(signal, forward);
  const cleanup = () => { for (const signal of signals) process.off(signal, forward); };
  child.once('error', (error) => {
    cleanup();
    console.error(`pyro: ${error.message}`);
    process.exitCode = 1;
  });
  child.once('exit', (code, signal) => {
    cleanup();
    if (signal) process.kill(process.pid, signal);
    else {
      if (help && code === 0) process.stdout.write(PACKAGE_COMMANDS);
      process.exitCode = code ?? 1;
    }
  });
} catch (error) {
  console.error(`pyro: ${error instanceof Error ? error.message : error}`);
  process.exitCode = 1;
}
