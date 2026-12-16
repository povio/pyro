import { renderVideo } from './render.js';
import type { ResolutionPreset, TtsConfig, TtsProvider } from './types.js';

export const HELP = `usage: pyro video <script.json|workdir> [options]

Render a narrated, captioned walkthrough MP4 from a JSON script using Pyro's
in-process raw yuv420p pipeline (6K source shots -> crisp FHD/1440p/4K video).

options:
  --out <file.mp4>          output MP4 file path (overrides --name)
  --name <name>             output base filename (default from script or "walkthrough")
  --title <title>           MP4 metadata title
  --resolution <preset>     fhd (1920x1080, default), qhd/1440p (2560x1440), or 4k (3840x2160)
  --fps <n>                 frame rate (default 30)
  --drift <n>               close-up zoom drift (default 0.06; 0 enables static-frame dedup)
  --workers <n>             parallel Pyro render workers (default min(8, CPU cores))
  --tts <provider>          auto (Kokoro -> Edge fallback), kokoro, edge, or none
  --voice <name>            TTS voice (default: am_michael for kokoro, en-US-AndrewNeural for edge)
  --speed <n>               Kokoro speaking speed multiplier (default 1.28)
  --rate <pct>              Edge-TTS rate string (default +4%)
  --no-cache                bypass the content-hash TTS cache
  --also-1440p              when rendering 4k, also write a <name>-1440p.mp4 under 19.5 MB
  --bin <path>              path to the pyro native binary
  -h, --help                this help`;

const VALUE_FLAGS = new Set([
  'out',
  'name',
  'title',
  'resolution',
  'fps',
  'drift',
  'workers',
  'tts',
  'voice',
  'speed',
  'rate',
  'bin',
]);
const BOOL_FLAGS = new Set(['no-cache', 'also-1440p', 'help']);

class UsageError extends Error {}

function parseArgs(argv: string[]): { positional: string[]; values: Map<string, string>; flags: Set<string> } {
  const positional: string[] = [];
  const values = new Map<string, string>();
  const flags = new Set<string>();

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '-h') {
      flags.add('help');
      continue;
    }
    const m = /^--([a-z0-9-]+)(?:=(.*))?$/s.exec(arg);
    if (!m) {
      if (arg.startsWith('-')) throw new UsageError(`unknown option ${arg}`);
      positional.push(arg);
      continue;
    }
    const key = m[1];
    if (BOOL_FLAGS.has(key)) {
      flags.add(key);
      continue;
    }
    if (!VALUE_FLAGS.has(key)) throw new UsageError(`unknown option --${key}`);
    const val = m[2] !== undefined ? m[2] : argv[++i];
    if (val === undefined) throw new UsageError(`option --${key} requires a value`);
    values.set(key, val);
  }
  return { positional, values, flags };
}

export async function main(argv: string[]): Promise<number> {
  try {
    const args = parseArgs(argv);
    if (args.flags.has('help') || args.positional.length === 0) {
      console.log(HELP);
      return args.flags.has('help') ? 0 : 2;
    }
    const input = args.positional[0];
    const resolution = args.values.get('resolution') as ResolutionPreset | undefined;
    if (resolution && !['fhd', 'qhd', '1440p', '4k'].includes(resolution)) {
      throw new UsageError(`invalid --resolution "${resolution}" (expected fhd, qhd, 1440p, or 4k)`);
    }
    const ttsProvider = args.values.get('tts') as TtsProvider | undefined;
    if (ttsProvider && !['auto', 'kokoro', 'edge', 'none'].includes(ttsProvider)) {
      throw new UsageError(`invalid --tts "${ttsProvider}" (expected auto, kokoro, edge, or none)`);
    }

    const fpsStr = args.values.get('fps');
    const fps = fpsStr !== undefined ? Number(fpsStr) : undefined;
    if (fps !== undefined && (!Number.isFinite(fps) || fps <= 0)) {
      throw new UsageError(`invalid --fps "${fpsStr}"`);
    }

    const driftStr = args.values.get('drift');
    const drift = driftStr !== undefined ? Number(driftStr) : undefined;
    if (drift !== undefined && (!Number.isFinite(drift) || drift < 0)) {
      throw new UsageError(`invalid --drift "${driftStr}"`);
    }

    const workersStr = args.values.get('workers');
    const workers = workersStr !== undefined ? Number(workersStr) : undefined;
    if (workers !== undefined && (!Number.isInteger(workers) || workers < 1)) {
      throw new UsageError(`invalid --workers "${workersStr}"`);
    }

    const speedStr = args.values.get('speed');
    const speed = speedStr !== undefined ? Number(speedStr) : undefined;
    if (speed !== undefined && (!Number.isFinite(speed) || speed <= 0)) {
      throw new UsageError(`invalid --speed "${speedStr}"`);
    }

    const tts: TtsConfig = {
      ...(ttsProvider ? { provider: ttsProvider } : {}),
      ...(args.values.has('voice') ? { voice: args.values.get('voice') } : {}),
      ...(speed !== undefined ? { speed } : {}),
      ...(args.values.has('rate') ? { rate: args.values.get('rate') } : {}),
      ...(args.flags.has('no-cache') ? { noCache: true } : {}),
    };

    const res = await renderVideo({
      input,
      out: args.values.get('out'),
      name: args.values.get('name'),
      title: args.values.get('title'),
      resolution,
      fps,
      drift,
      workers,
      ...(Object.keys(tts).length > 0 ? { tts } : {}),
      ...(args.flags.has('also-1440p') ? { also1440p: true } : {}),
      bin: args.values.get('bin'),
    });

    for (const c of res.chapters) {
      const m = Math.floor(c.startMs / 60000);
      const s = String(Math.floor(c.startMs / 1000) % 60).padStart(2, '0');
      console.log(`${m}:${s} ${c.title}`);
    }
    const extra = res.secondaryPath ? `, ${res.secondaryPath}` : '';
    console.log(
      `done: ${res.durationSec.toFixed(1)}s (${res.totalFrames} frames) in ${res.timings.totalSec.toFixed(2)}s -> ${res.outputPath}${extra}`,
    );
    return 0;
  } catch (error) {
    if (error instanceof UsageError) {
      console.error(`pyro video: ${error.message}\n`);
      console.error(HELP);
      return 2;
    }
    console.error(`pyro video: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}
