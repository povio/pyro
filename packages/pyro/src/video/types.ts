export type ResolutionPreset = 'fhd' | 'qhd' | '1440p' | '4k';

export type TtsProvider = 'auto' | 'kokoro' | 'edge' | 'none';

export interface VideoTheme {
  /** CSS background for the canvas (default neutral dark radial gradient). */
  background?: string;
  /** Primary text and title color (default '#f8fafc'). */
  text?: string;
  /** Accent color for subtitles and step labels (default '#94a3b8'). */
  accent?: string;
  /** Spotlight dim color around the focused region (default 'rgba(9,11,16,.64)'). */
  dim?: string;
  /** CSS font-family stack (default '"Avenir Next","Helvetica Neue",system-ui,sans-serif'). */
  font?: string;
}

export interface TtsConfig {
  /** TTS engine: 'auto' (Kokoro first, Edge-TTS fallback), 'kokoro', 'edge', or 'none' (silent). */
  provider?: TtsProvider;
  /** Voice name ('am_michael' for Kokoro, 'en-US-AndrewNeural' for Edge-TTS). */
  voice?: string;
  /** Speaking speed multiplier for Kokoro (default 1.28). */
  speed?: number;
  /** Speaking rate string for Edge-TTS (default '+4%'). */
  rate?: string;
  /** Silence gap in seconds between sentences in Kokoro multi-sentence scenes (default 0.10). */
  gap?: number;
  /** Directory for content-hashed TTS audio & SRT cache (default '<workdir>/.pyro-tts-cache'). */
  cacheDir?: string;
  /** Bypass reading/writing the TTS cache. */
  noCache?: boolean;
}

export interface VideoSceneInput {
  /** Title card heading (renders centered title card instead of a UI shot). */
  card?: string;
  /** Optional subtitle shown below the card heading. */
  sub?: string;
  /** Optional logo/image path shown above the card heading (none by default). */
  logo?: string;
  /** Backward-compatible alias for `logo`. */
  mascot?: string;
  /** Shot name prefix for `shots/<shot>-full.{jpg,png}` and `shots/<shot>-zoom.png`, or generated name for live capture. */
  shot?: string;
  /** Optional URL for live 6K capture via Pyro before rendering frames. */
  url?: string;
  /** Optional CSS selector to measure `region` and `radius` automatically during live capture. */
  selector?: string;
  /** Viewport CSS dimensions for live capture (default { width: 1512, height: 882 }). */
  viewport?: { width: number; height: number };
  /** Device scale factor for live capture (default 4 -> 6048x3528 6K). */
  captureDsf?: number;
  /** Optional settle wait in ms after navigation during live capture. */
  waitMs?: number;
  /** Target region [x0, y0, x1, y1] in full-shot pixels. */
  region?: [number, number, number, number];
  /** Spotlight & close-up corner radius in full-shot pixels (default 6, or auto-measured from `selector`). */
  radius?: number;
  /** Consecutive scenes sharing the same `page` pan smoothly between close-ups instead of zooming out. */
  page?: string;
  /** Step label shown bottom-left and used for MP4 chapter names (e.g. '1 · Mandatory To-Dos'). */
  step?: string;
  /** Narration text & caption source. */
  text: string;
  /** Explicit scene duration in seconds (used when `tts.provider === 'none'`, otherwise derived from audio). */
  duration?: number;
}

export interface VideoScript {
  /** Video title written into MP4 metadata. */
  title?: string;
  /** Output base filename (without .mp4), default 'walkthrough'. */
  name?: string;
  /** Output resolution preset: 'fhd' (1920x1080, default), 'qhd'/'1440p' (2560x1440), or '4k' (3840x2160). */
  resolution?: ResolutionPreset;
  /** Frame rate (default 30). */
  fps?: number;
  /** Subtle close-up zoom drift (default 0.06; set to 0 for static-frame deduplication during holds). */
  drift?: number;
  /** Number of parallel Pyro render connections / chunk workers (default min(8, cpus)). */
  workers?: number;
  /** Visual theme (background, text, accent, spotlight dim, font). */
  theme?: VideoTheme;
  /** Text-to-speech configuration. */
  tts?: TtsConfig;
  /** Also encode a secondary 1440p MP4 capped under 19.5 MB (when output is 4k). */
  also1440p?: boolean;
  /** Ordered list of title cards and UI shot scenes. */
  scenes: VideoSceneInput[];
}

export interface RenderVideoOptions {
  /** Path to `script.json` or a working directory containing `script.json`. */
  input: string;
  /** Optional explicit output `.mp4` path (overrides `name`). */
  out?: string;
  /** Output base name (overrides `script.name`). */
  name?: string;
  /** Metadata title (overrides `script.title`). */
  title?: string;
  /** Resolution preset (overrides `script.resolution`). */
  resolution?: ResolutionPreset;
  /** Frame rate (overrides `script.fps`). */
  fps?: number;
  /** Close-up zoom drift (overrides `script.drift`). */
  drift?: number;
  /** Parallel render workers (overrides `script.workers`). */
  workers?: number;
  /** Visual theme overrides (merged over `script.theme`). */
  theme?: VideoTheme;
  /** TTS overrides (merged over `script.tts`). */
  tts?: TtsConfig;
  /** Also produce a secondary `<name>-1440p.mp4` under 19.5 MB. */
  also1440p?: boolean;
  /** Optional path to the `pyro` native binary (falls back to $PYRO_BIN / bundled binary). */
  bin?: string;
  /** Optional logger callback (defaults to console.log). */
  log?: (msg: string) => void;
}

export interface ChapterInfo {
  startMs: number;
  title: string;
}

export interface RenderVideoResult {
  outputPath: string;
  secondaryPath?: string;
  durationSec: number;
  totalFrames: number;
  chapters: ChapterInfo[];
  timings: {
    ttsSec: number;
    captureSec: number;
    renderSec: number;
    muxSec: number;
    totalSec: number;
  };
}

function assertObject(value: unknown, label: string): asserts value is Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error(`Invalid ${label}: expected a JSON object`);
  }
}

function validateScene(raw: unknown, index: number): VideoSceneInput {
  assertObject(raw, `scene[${index}]`);
  if (typeof raw.text !== 'string' || !raw.text.trim()) {
    throw new Error(`Invalid scene[${index}]: "text" must be a non-empty string`);
  }
  const isCard = raw.card !== undefined;
  if (isCard && (typeof raw.card !== 'string' || !raw.card.trim())) {
    throw new Error(`Invalid scene[${index}]: "card" must be a non-empty string`);
  }
  if (!isCard) {
    if (raw.shot === undefined && raw.url === undefined) {
      throw new Error(`Invalid scene[${index}]: shot scene requires "shot" or "url"`);
    }
    if (raw.shot !== undefined && (typeof raw.shot !== 'string' || !raw.shot.trim())) {
      throw new Error(`Invalid scene[${index}]: "shot" must be a non-empty string`);
    }
    if (raw.url !== undefined && (typeof raw.url !== 'string' || !raw.url.trim())) {
      throw new Error(`Invalid scene[${index}]: "url" must be a non-empty string`);
    }
    if (raw.region !== undefined) {
      if (
        !Array.isArray(raw.region) ||
        raw.region.length !== 4 ||
        raw.region.some((n) => typeof n !== 'number' || !Number.isFinite(n))
      ) {
        throw new Error(`Invalid scene[${index}]: "region" must be [x0, y0, x1, y1]`);
      }
      if (raw.region[2] <= raw.region[0] || raw.region[3] <= raw.region[1]) {
        throw new Error(`Invalid scene[${index}]: "region" must satisfy x1 > x0 and y1 > y0`);
      }
    } else if (raw.url === undefined) {
      throw new Error(`Invalid scene[${index}]: static shot scene requires "region" [x0, y0, x1, y1]`);
    }
  }
  if (raw.radius !== undefined && (typeof raw.radius !== 'number' || raw.radius < 0 || !Number.isFinite(raw.radius))) {
    throw new Error(`Invalid scene[${index}]: "radius" must be a non-negative number`);
  }
  if (raw.duration !== undefined && (typeof raw.duration !== 'number' || raw.duration <= 0 || !Number.isFinite(raw.duration))) {
    throw new Error(`Invalid scene[${index}]: "duration" must be a positive number`);
  }
  return raw as unknown as VideoSceneInput;
}

/**
 * Validates and normalizes a video script JSON payload.
 * Accepts either a compact array of scenes (compatible with `feature-video/script.json`)
 * or a full `{ title, resolution, tts, scenes }` object.
 */
export function parseVideoScript(raw: unknown): VideoScript {
  const obj: Record<string, unknown> = Array.isArray(raw) ? { scenes: raw } : (() => {
    assertObject(raw, 'video script');
    return raw;
  })();

  if (!Array.isArray(obj.scenes) || obj.scenes.length === 0) {
    throw new Error('Invalid video script: "scenes" must be a non-empty array');
  }
  const scenes = obj.scenes.map((sc, i) => validateScene(sc, i));

  if (obj.resolution !== undefined && !['fhd', 'qhd', '1440p', '4k'].includes(String(obj.resolution))) {
    throw new Error(`Invalid video script: "resolution" must be 'fhd', 'qhd', '1440p', or '4k'`);
  }
  if (obj.fps !== undefined && (typeof obj.fps !== 'number' || obj.fps <= 0 || !Number.isFinite(obj.fps))) {
    throw new Error('Invalid video script: "fps" must be a positive number');
  }
  if (obj.drift !== undefined && (typeof obj.drift !== 'number' || obj.drift < 0 || !Number.isFinite(obj.drift))) {
    throw new Error('Invalid video script: "drift" must be a non-negative number');
  }
  if (obj.workers !== undefined && (typeof obj.workers !== 'number' || obj.workers < 1 || !Number.isInteger(obj.workers))) {
    throw new Error('Invalid video script: "workers" must be a positive integer');
  }

  if (obj.theme !== undefined) {
    assertObject(obj.theme, 'video script theme');
    for (const k of ['background', 'text', 'accent', 'dim', 'font'] as const) {
      if (obj.theme[k] !== undefined && typeof obj.theme[k] !== 'string') {
        throw new Error(`Invalid video script: "theme.${k}" must be a string`);
      }
    }
  }
  return {
    ...(typeof obj.title === 'string' ? { title: obj.title } : {}),
    ...(typeof obj.name === 'string' ? { name: obj.name } : {}),
    ...(obj.resolution !== undefined ? { resolution: obj.resolution as ResolutionPreset } : {}),
    ...(obj.fps !== undefined ? { fps: obj.fps } : {}),
    ...(obj.drift !== undefined ? { drift: obj.drift } : {}),
    ...(obj.workers !== undefined ? { workers: obj.workers } : {}),
    ...(obj.theme !== undefined ? { theme: obj.theme as VideoTheme } : {}),
    ...(obj.tts !== undefined ? { tts: obj.tts as TtsConfig } : {}),
    ...(typeof obj.also1440p === 'boolean' ? { also1440p: obj.also1440p } : {}),
    scenes,
  };
}
