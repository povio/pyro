import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { audioDuration, concatWavsWithGap, writeSilentWav } from './media.js';
import type { TtsConfig, TtsProvider, VideoSceneInput } from './types.js';

export interface SrtCue {
  start: number;
  end: number;
  text: string;
}

export interface SynthesizedScene {
  audioPath: string;
  srtPath: string;
  cues: SrtCue[];
  durationSec: number;
  cached: boolean;
}

const DEFAULT_KOKORO_VOICE = 'am_michael';
const DEFAULT_KOKORO_SPEED = 1.28;
const DEFAULT_KOKORO_GAP = 0.10;
const DEFAULT_EDGE_VOICE = 'en-US-AndrewNeural';
const DEFAULT_EDGE_RATE = '+4%';

/** Splits narration prose into sentence strings for synced TTS and captions. */
export function splitSentences(text: string): string[] {
  const normalized = text.replace(/\s+/g, ' ').trim();
  if (!normalized) return [];
  const parts = normalized.match(/[^.!?…]+(?:[.!?…]+|$)/g);
  return (parts ?? [normalized]).map((s) => s.trim()).filter(Boolean);
}

/** Formats seconds into an SRT timestamp (`HH:MM:SS,mmm`). */
export function formatSrtTime(sec: number): string {
  const totalMs = Math.max(0, Math.round(sec * 1000));
  const ms = totalMs % 1000;
  const totalS = Math.floor(totalMs / 1000);
  const s = totalS % 60;
  const totalM = Math.floor(totalS / 60);
  const m = totalM % 60;
  const h = Math.floor(totalM / 60);
  const pad = (n: number, w = 2) => String(n).padStart(w, '0');
  return `${pad(h)}:${pad(m)}:${pad(s)},${pad(ms, 3)}`;
}

function toSec(v: string): number {
  const [h, m, r] = v.split(':');
  return Number(h) * 3600 + Number(m) * 60 + Number(r.replace(',', '.'));
}

/** Parses `.srt` subtitle blocks into `{ start, end, text }` cues. */
export function parseSrt(content: string): SrtCue[] {
  const trimmed = content.trim();
  if (!trimmed) return [];
  return trimmed.split(/\n\s*\n/).map((block) => {
    const lines = block.split('\n');
    const [a, b] = lines[1].split(' --> ');
    return { start: toSec(a.trim()), end: toSec(b.trim()), text: lines.slice(2).join(' ').trim() };
  });
}

/** Computes a stable content-hash key for TTS caching. */
export function ttsCacheKey(provider: string, voice: string, pacing: string, text: string): string {
  return createHash('sha256')
    .update(JSON.stringify([provider, voice, pacing, text.trim()]))
    .digest('hex')
    .slice(0, 24);
}

function hasCommand(cmd: string): boolean {
  const r = spawnSync('which', [cmd], { stdio: 'ignore' });
  return r.status === 0;
}

interface KokoroInstance {
  generate(text: string, opts: { voice: string; speed: number }): Promise<{ save(path: string): Promise<void> }>;
}

interface KokoroFactory {
  from_pretrained(id: string, opts: { dtype: string; device: string }): Promise<KokoroInstance>;
}

let cachedKokoroPromise: Promise<KokoroInstance> | undefined;

async function importKokoroModule(workDir: string): Promise<KokoroFactory | null> {
  const extract = (mod: unknown): KokoroFactory | null => {
    const m = mod as { KokoroTTS?: KokoroFactory; default?: { KokoroTTS?: KokoroFactory } } | null;
    return m?.KokoroTTS ?? m?.default?.KokoroTTS ?? null;
  };
  const pkg = 'kokoro-js';
  try {
    const direct = extract(await import(pkg));
    if (direct) return direct;
  } catch {}
  for (const dir of new Set([workDir, process.cwd()])) {
    try {
      const req = createRequire(path.join(dir, 'package.json'));
      const resolved = req.resolve(pkg);
      const fromDir = extract(await import(pathToFileURL(resolved).href));
      if (fromDir) return fromDir;
    } catch {}
  }
  return null;
}

async function tryLoadKokoro(workDir: string, log?: (m: string) => void): Promise<KokoroInstance | null> {
  try {
    if (!cachedKokoroPromise) {
      const factory = await importKokoroModule(workDir);
      if (!factory) return null;
      log?.('Loading Kokoro-82M (q8, cpu)...');
      cachedKokoroPromise = factory.from_pretrained('onnx-community/Kokoro-82M-v1.0-ONNX', {
        dtype: 'q8',
        device: 'cpu',
      });
    }
    return await cachedKokoroPromise;
  } catch {
    cachedKokoroPromise = undefined;
    return null;
  }
}

function resolveEdgeRunner(): { cmd: string; prefix: string[] } | null {
  if (hasCommand('edge-tts')) return { cmd: 'edge-tts', prefix: [] };
  if (hasCommand('uvx')) return { cmd: 'uvx', prefix: ['edge-tts'] };
  return null;
}

function runEdgeTts(runner: { cmd: string; prefix: string[] }, voice: string, rate: string, text: string, mp3: string, srt: string): void {
  for (let i = 0; ; i++) {
    try {
      execFileSync(
        runner.cmd,
        [...runner.prefix, '--voice', voice, `--rate=${rate}`, '--text', text, '--write-media', mp3, '--write-subtitles', srt],
        { stdio: ['ignore', 'pipe', 'pipe'] },
      );
      return;
    } catch (error) {
      if (i === 4) throw error;
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1000 * 2 ** (i + 1));
    }
  }
}

function buildSrtContent(cues: SrtCue[]): string {
  return (
    cues
      .map((c, i) => `${i + 1}\n${formatSrtTime(c.start)} --> ${formatSrtTime(c.end)}\n${c.text}`)
      .join('\n\n') + '\n'
  );
}

function tryAssembleKokoroFromCache(
  scenes: VideoSceneInput[],
  voice: string,
  speed: number,
  gap: number,
  cacheDir: string,
  outDir: string,
): SynthesizedScene[] | null {
  const sceneSentences = scenes.map((sc) => splitSentences(sc.text));
  for (const sentences of sceneSentences) {
    for (const sentence of sentences) {
      const key = ttsCacheKey('kokoro', voice, String(speed), sentence);
      if (!fs.existsSync(path.join(cacheDir, `${key}.wav`))) {
        return null;
      }
    }
  }

  return scenes.map((_, k) => {
    const id = String(k).padStart(2, '0');
    const outWav = path.join(outDir, `n${id}.wav`);
    const outSrt = path.join(outDir, `n${id}.srt`);
    const sentences = sceneSentences[k];
    const partPaths: string[] = [];
    const partDurs: number[] = [];

    for (let i = 0; i < sentences.length; i++) {
      const key = ttsCacheKey('kokoro', voice, String(speed), sentences[i]);
      const cachedWav = path.join(cacheDir, `${key}.wav`);
      const partWav = path.join(outDir, `n${id}_p${i}.wav`);
      fs.copyFileSync(cachedWav, partWav);
      partPaths.push(partWav);
      partDurs.push(audioDuration(partWav));
    }

    concatWavsWithGap(partPaths, gap, outWav);
    let cursor = 0;
    const cues: SrtCue[] = sentences.map((sentence, i) => {
      const start = cursor;
      const end = start + partDurs[i];
      cursor = end + gap;
      return { start, end, text: sentence };
    });
    fs.writeFileSync(outSrt, buildSrtContent(cues));
    return { audioPath: outWav, srtPath: outSrt, cues, durationSec: audioDuration(outWav), cached: true };
  });
}

async function resolveProvider(
  requested: TtsProvider,
  workDir: string,
  log?: (m: string) => void,
): Promise<{ provider: 'kokoro' | 'edge' | 'none'; kokoro?: KokoroInstance; edge?: { cmd: string; prefix: string[] } }> {
  if (requested === 'none') return { provider: 'none' };
  if (requested === 'kokoro') {
    const kokoro = await tryLoadKokoro(workDir, log);
    if (!kokoro) {
      throw new Error('TTS provider "kokoro" requested, but "kokoro-js" is not installed. Run `npm install kokoro-js` or pass `--tts edge` / `--tts none`.');
    }
    return { provider: 'kokoro', kokoro };
  }
  if (requested === 'edge') {
    const edge = resolveEdgeRunner();
    if (!edge) {
      throw new Error('TTS provider "edge" requested, but neither `edge-tts` nor `uvx` was found on PATH.');
    }
    return { provider: 'edge', edge };
  }
  const kokoro = await tryLoadKokoro(workDir, log);
  if (kokoro) return { provider: 'kokoro', kokoro };
  const edge = resolveEdgeRunner();
  if (edge) {
    log?.('kokoro-js not found; falling back to edge-tts');
    return { provider: 'edge', edge };
  }
  throw new Error('No TTS backend available: install `kokoro-js` (recommended local TTS), install `edge-tts`/`uvx`, or pass `--tts none` for silent output.');
}

/** Synthesizes audio + SRT subtitles for all scenes using content-hash caching (zero ffmpeg/ffprobe). */
export async function synthesizeScenes(
  scenes: VideoSceneInput[],
  cfg: TtsConfig,
  outDir: string,
  workDir: string,
  pyroBin?: string,
  log?: (m: string) => void,
): Promise<SynthesizedScene[]> {
  const requested: TtsProvider = cfg.provider ?? 'auto';
  const cacheDir = path.resolve(workDir, cfg.cacheDir ?? '.pyro-tts-cache');
  const useCache = !cfg.noCache;
  if (useCache) fs.mkdirSync(cacheDir, { recursive: true });

  // Fast path: if every Kokoro sentence is already cached, skip loading kokoro-js/ONNX completely.
  if (useCache && (requested === 'kokoro' || requested === 'auto')) {
    const voice = cfg.voice ?? DEFAULT_KOKORO_VOICE;
    const speed = cfg.speed ?? DEFAULT_KOKORO_SPEED;
    const gap = cfg.gap ?? DEFAULT_KOKORO_GAP;
    const cachedAll = tryAssembleKokoroFromCache(scenes, voice, speed, gap, cacheDir, outDir);
    if (cachedAll) return cachedAll;
  }

  const resolved = await resolveProvider(requested, workDir, log);

  if (resolved.provider === 'none') {
    return scenes.map((sc, k) => {
      const id = String(k).padStart(2, '0');
      const outWav = path.join(outDir, `n${id}.wav`);
      const outSrt = path.join(outDir, `n${id}.srt`);
      const words = sc.text.trim().split(/\s+/).filter(Boolean).length;
      const totalDur = sc.duration ?? Math.max(3.2, words / 2.6);
      writeSilentWav(outWav, totalDur);
      const sentences = splitSentences(sc.text);
      const totalChars = sentences.reduce((acc, s) => acc + s.length, 0) || 1;
      let cursor = 0;
      const cues: SrtCue[] = sentences.map((s) => {
        const share = totalDur * (s.length / totalChars);
        const cue = { start: cursor, end: cursor + share, text: s };
        cursor += share;
        return cue;
      });
      fs.writeFileSync(outSrt, buildSrtContent(cues));
      return { audioPath: outWav, srtPath: outSrt, cues, durationSec: totalDur, cached: false };
    });
  }

  if (resolved.provider === 'edge') {
    const voice = cfg.voice ?? DEFAULT_EDGE_VOICE;
    const rate = cfg.rate ?? DEFAULT_EDGE_RATE;
    const runner = resolved.edge!;
    return Promise.all(
      scenes.map(async (sc, k) => {
        const id = String(k).padStart(2, '0');
        const outMp3 = path.join(outDir, `n${id}.mp3`);
        const outSrt = path.join(outDir, `n${id}.srt`);
        const key = ttsCacheKey('edge', voice, rate, sc.text);
        const cachedMp3 = path.join(cacheDir, `${key}.mp3`);
        const cachedSrt = path.join(cacheDir, `${key}.srt`);
        let cached = false;
        if (useCache && fs.existsSync(cachedMp3) && fs.existsSync(cachedSrt)) {
          fs.copyFileSync(cachedMp3, outMp3);
          fs.copyFileSync(cachedSrt, outSrt);
          cached = true;
        } else {
          runEdgeTts(runner, voice, rate, sc.text, outMp3, outSrt);
          if (useCache) {
            fs.copyFileSync(outMp3, cachedMp3);
            fs.copyFileSync(outSrt, cachedSrt);
          }
        }
        const cues = parseSrt(fs.readFileSync(outSrt, 'utf8'));
        const durationSec = audioDuration(outMp3, pyroBin);
        return { audioPath: outMp3, srtPath: outSrt, cues, durationSec, cached };
      }),
    );
  }

  // Kokoro local TTS (single ONNX model instance, per-sentence content-hash cache).
  const kokoro = resolved.kokoro!;
  const voice = cfg.voice ?? DEFAULT_KOKORO_VOICE;
  const speed = cfg.speed ?? DEFAULT_KOKORO_SPEED;
  const gap = cfg.gap ?? DEFAULT_KOKORO_GAP;
  const results: SynthesizedScene[] = [];

  for (let k = 0; k < scenes.length; k++) {
    const sc = scenes[k];
    const id = String(k).padStart(2, '0');
    const outWav = path.join(outDir, `n${id}.wav`);
    const outSrt = path.join(outDir, `n${id}.srt`);
    const sentences = splitSentences(sc.text);
    const partPaths: string[] = [];
    const partDurs: number[] = [];
    let allCached = true;

    for (let i = 0; i < sentences.length; i++) {
      const sentence = sentences[i];
      const key = ttsCacheKey('kokoro', voice, String(speed), sentence);
      const cachedWav = path.join(cacheDir, `${key}.wav`);
      const partWav = path.join(outDir, `n${id}_p${i}.wav`);
      if (useCache && fs.existsSync(cachedWav)) {
        fs.copyFileSync(cachedWav, partWav);
      } else {
        allCached = false;
        const audio = await kokoro.generate(sentence, { voice, speed });
        await audio.save(partWav);
        if (useCache) fs.copyFileSync(partWav, cachedWav);
      }
      partPaths.push(partWav);
      partDurs.push(audioDuration(partWav));
    }

    concatWavsWithGap(partPaths, gap, outWav);
    let cursor = 0;
    const cues: SrtCue[] = sentences.map((sentence, i) => {
      const start = cursor;
      const end = start + partDurs[i];
      cursor = end + gap;
      return { start, end, text: sentence };
    });
    fs.writeFileSync(outSrt, buildSrtContent(cues));
    const durationSec = audioDuration(outWav);
    results.push({ audioPath: outWav, srtPath: outSrt, cues, durationSec, cached: allCached });
  }

  return results;
}
