/**
 * A demo as a `script.json` for the feature-video skill (packages/skills/feature-video).
 *
 * The skill's format: `{ title, languages, theme, scenes }`. A card scene has `card`, `sub`, `text`.
 * A shot scene has `shot` (shots/<shot>-full.jpg and -zoom.png), `region` ([left, top, right, bottom]
 * of the close-up in the full screenshot's pixels), `page` (scenes that share it pan instead of
 * zooming out), `step` ("N · Title", the chapter) and `text` (the narration).
 *
 * Two things here are Studio's and are ignored by the renderer: `capture` on a shot scene says
 * what to open to take the shot (route, state, size, focus, the action before the next shot), and
 * the top-level `studio` block says where the script came from.
 */
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, StepAction, Demo, DemoStep } from '@/model/types';
import { DEMO_FILE } from '@/sim/world/base';
import { stateOf, videoSeconds, viewportOf } from './model';

export type VideoMode = 'stills' | 'live';
export type VideoSize = '1080p' | '1440p';
export interface VideoOptions {
  mode: VideoMode;
  /** Language code of the narration as written. */
  lang: string;
  /** An edge-tts voice of that language. */
  voice: string;
  size: VideoSize;
  /** Start with a title card. */
  intro: boolean;
}

export const VIDEO_MODES: { value: VideoMode; label: string; text: string }[] = [
  { value: 'stills', label: 'Stills with narration', text: 'One sharp screenshot per step. The video eases into the focus while the narration plays. Rendered by feature-video.' },
  { value: 'live', label: 'Live motion', text: 'Pyro records each step as it happens, the action included, and the narration is laid over the recording.' },
];
export const VIDEO_SIZES: { value: VideoSize; label: string; pixels: string }[] = [
  { value: '1080p', label: '1080p', pixels: '1920 × 1080' },
  { value: '1440p', label: '1440p', pixels: '2560 × 1440' },
];
export const LANGUAGES: { code: string; label: string; voices: { id: string; label: string }[] }[] = [
  { code: 'en', label: 'English', voices: [{ id: 'en-US-AndrewNeural', label: 'Andrew (US)' }, { id: 'en-US-AvaNeural', label: 'Ava (US)' }, { id: 'en-GB-RyanNeural', label: 'Ryan (UK)' }, { id: 'en-GB-SoniaNeural', label: 'Sonia (UK)' }] },
  { code: 'sl', label: 'Slovenščina', voices: [{ id: 'sl-SI-PetraNeural', label: 'Petra' }, { id: 'sl-SI-RokNeural', label: 'Rok' }] },
  { code: 'de', label: 'Deutsch', voices: [{ id: 'de-DE-KatjaNeural', label: 'Katja' }, { id: 'de-DE-ConradNeural', label: 'Conrad' }] },
];
export const DEFAULT_OPTIONS: VideoOptions = { mode: 'stills', lang: 'en', voice: 'en-US-AndrewNeural', size: '1440p', intro: true };

/** Device pixels per CSS pixel of a capture (references/capture.md): close-ups stay sharp. */
export const DEVICE_SCALE = 3;
/** CSS pixels kept around the focus in a close-up. */
const PAD = 16;

/** A box in the step's screen, in CSS pixels. */
export type Box = [left: number, top: number, right: number, bottom: number];

export interface ShotScene {
  shot: string;
  region: Box;
  page: string;
  step: string;
  text: string;
  capture: {
    route: string;
    state: string;
    viewport: string;
    width: number;
    height: number;
    deviceScaleFactor: number;
    /** The elements the close-up frames, as node ids and as selectors for a capture script. */
    focus: string[];
    targets: string[];
    /** What happens on this step before the next shot. */
    do?: StepAction;
    /** Live motion: the recording of this step. */
    clip?: string;
  };
}
export interface CardScene {
  card: string;
  sub?: string;
  text: string;
}
export interface VideoScript {
  title: string;
  languages: { code: string; voice: string; label: string }[];
  theme?: { accent: string };
  scenes: (CardScene | ShotScene)[];
  studio: {
    demo: string;
    file: string;
    repo: string;
    branch: string;
    commit: string;
    mode: VideoMode;
    size: VideoSize;
    overlay: Demo['overlay'];
    seconds: number;
    output: string;
  };
}

const pageOf = (step: DemoStep): string =>
  [step.route.replace(/^\/+/, '').replace(/[^a-z0-9]+/gi, '-') || 'home', stateOf(step), viewportOf(step) === 'desktop' ? undefined : viewportOf(step)].filter(Boolean).join('--');

/** The close-up of a step in the full screenshot's pixels: its focus with some room, or the whole screen. */
export function regionOf(step: DemoStep, focus: Box | null): Box {
  const { width, height } = VIEWPORTS[viewportOf(step)];
  const px = (n: number) => Math.round(n * DEVICE_SCALE);
  if (!focus) return [0, 0, px(width), px(height)];
  const left = Math.max(0, Math.min(width, focus[0] - PAD));
  const top = Math.max(0, Math.min(height, focus[1] - PAD));
  const right = Math.max(0, Math.min(width, focus[2] + PAD));
  const bottom = Math.max(0, Math.min(height, focus[3] + PAD));
  // A focus that is off the screen leaves nothing to frame.
  if (right - left < 8 || bottom - top < 8) return [0, 0, px(width), px(height)];
  return [px(left), px(top), px(right), px(bottom)];
}

export const introText = (demo: Demo): string => demo.description?.trim() || demo.name;
/** Steps the video cannot use yet: the renderer times every scene by its narration. */
export const silentSteps = (demo: Demo): number[] => demo.steps.map((s, i) => (s.narration.trim() ? -1 : i)).filter((i) => i >= 0);
export const outputName = (demo: Demo, size: VideoSize): string => `${demo.id}-${size}.mp4`;
export const durationOf = (demo: Demo, options: Pick<VideoOptions, 'intro'>): number => videoSeconds(demo.steps.map((s) => s.narration), options.intro ? introText(demo) : undefined);

export function buildScript(input: {
  demo: Demo;
  spec: AppSpec;
  /** Where each step's focus is on its screen, in CSS pixels (measured on the stills). null: no focus. */
  focus: (Box | null)[];
  options: VideoOptions;
  repo: string;
  branch: string;
  commit: string;
}): VideoScript {
  const { demo, spec, options } = input;
  const language = LANGUAGES.find((l) => l.code === options.lang) ?? LANGUAGES[0];
  const scenes: VideoScript['scenes'] = [];
  if (options.intro) scenes.push({ card: demo.name, ...(demo.description?.trim() ? { sub: demo.description.trim() } : {}), text: introText(demo) });
  demo.steps.forEach((step, i) => {
    const vp = viewportOf(step);
    const shot = `s${i + 1}`;
    scenes.push({
      shot,
      region: regionOf(step, input.focus[i] ?? null),
      page: pageOf(step),
      step: `${i + 1} · ${step.title.trim() || spec.routes[step.route]?.title || step.route}`,
      text: step.narration.trim(),
      capture: {
        route: step.route,
        state: stateOf(step) ?? 'default',
        viewport: vp,
        width: VIEWPORTS[vp].width,
        height: VIEWPORTS[vp].height,
        deviceScaleFactor: DEVICE_SCALE,
        focus: step.focus ?? [],
        targets: (step.focus ?? []).map((id) => `[data-node="${id}"]`),
        ...(step.do ? { do: step.do } : {}),
        ...(options.mode === 'live' ? { clip: `clips/${shot}.webm` } : {}),
      },
    });
  });
  const accent = spec.tokens['--color-primary'];
  return {
    title: demo.name,
    languages: [{ code: language.code, voice: options.voice, label: language.label }],
    ...(accent && /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i.test(accent) ? { theme: { accent } } : {}),
    scenes,
    studio: {
      demo: demo.id,
      file: DEMO_FILE(demo.id),
      repo: input.repo,
      branch: input.branch,
      commit: input.commit,
      mode: options.mode,
      size: options.size,
      overlay: demo.overlay,
      seconds: durationOf(demo, options),
      output: outputName(demo, options.size),
    },
  };
}

export const scriptText = (script: VideoScript): string => `${JSON.stringify(script, null, 2)}\n`;
