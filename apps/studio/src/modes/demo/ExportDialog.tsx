/**
 * Export a demo as a video. The script is real: a `script.json` in the feature-video format,
 * generated from the demo as this branch has it. The capture and the render are simulated here
 * (the desktop app runs them with Pyro and the feature-video skill), and the dialog says so.
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import { Camera, Download, FileVideo, Film, MonitorPlay } from 'lucide-react';
import { branchOf } from '@/model/git';
import { VIEWPORTS } from '@/model/types';
import type { AppSpec, Demo } from '@/model/types';
import { useHere } from '@/shell/here';
import type { Rows } from '@/sim/app';
import type { AppFrameHandle } from '@/sim/app/view';
import { Banner, Button, Checkbox, CodeBlock, Dialog, Field, Progress, Segmented, Select, Steps, cn, toast } from '@/ui';
import type { Step } from '@/ui';
import { FocusLayer, Screen, measureNodes, revealOffset, useNodeRects } from './frame';
import { clock, stateOf, stepPlace, viewportOf } from './model';
import type { Walked } from './model';
import { DEFAULT_OPTIONS, LANGUAGES, VIDEO_MODES, VIDEO_SIZES, buildScript, durationOf, outputName, scriptText, silentSteps } from './script';
import type { Box, VideoMode, VideoOptions, VideoScript, VideoSize } from './script';

/** How long each simulated stage shows. */
const CAPTURE_MS = 620;
const NARRATE_MS = 1100;
const RENDER_MS = 1500;
const PREVIEW = { width: 312, height: 196 };

export function ExportDialog({ demo, spec, rows, walked, onClose, onOpenStep }: { demo: Demo; spec: AppSpec; rows: Rows; walked: Walked[]; onClose: () => void; onOpenStep: (id: string) => void }) {
  const { ctx, project } = useHere();
  const [options, setOptions] = useState<VideoOptions>(DEFAULT_OPTIONS);
  /** -1: choosing. 0..n-1: capturing that step. n: narrating. n+1: rendering. n+2: done. */
  const [stage, setStage] = useState(-1);
  const [script, setScript] = useState<VideoScript | null>(null);
  const [showScript, setShowScript] = useState(false);
  const boxes = useRef<(Box | null)[]>([]);
  const frame = useRef<AppFrameHandle>(null);

  const n = demo.steps.length;
  const silent = silentSteps(demo);
  const seconds = durationOf(demo, options);
  const language = LANGUAGES.find((l) => l.code === options.lang) ?? LANGUAGES[0];
  const voice = language.voices.find((v) => v.id === options.voice) ?? language.voices[0];
  const branch = branchOf(project, ctx.workspace);
  const unsaved = ctx.workspace.working.length;
  const running = stage >= 0 && stage < n + 2;
  const done = stage === n + 2;
  const capturing = stage >= 0 && stage < n ? stage : -1;
  const shown = capturing >= 0 ? capturing : stage >= n ? n - 1 : 0;
  const step = demo.steps[shown];
  const vp = viewportOf(step);
  const scale = Math.min(PREVIEW.width / VIEWPORTS[vp].width, PREVIEW.height / VIEWPORTS[vp].height);

  // The stages play one after the other. A capture measures where the step's focus really is.
  useEffect(() => {
    if (stage < 0 || stage > n + 1) return;
    const wait = stage < n ? CAPTURE_MS : stage === n ? NARRATE_MS : RENDER_MS;
    const t = setTimeout(() => {
      if (stage < n) {
        const el = frame.current?.el;
        const s = demo.steps[stage];
        const found = el && s.focus?.length ? measureNodes(el, s.focus) : [];
        // A long screen is captured with its focus brought into view: the close-up is where the focus is then.
        const moved = revealOffset(el, s.focus, VIEWPORTS[viewportOf(s)].height * scale);
        boxes.current[stage] = found.length
          ? [Math.min(...found.map((r) => r.left)) / scale, (Math.min(...found.map((r) => r.top)) - moved) / scale, Math.max(...found.map((r) => r.left + r.width)) / scale, (Math.max(...found.map((r) => r.top + r.height)) - moved) / scale]
          : null;
      }
      if (stage === n + 1) {
        setScript(buildScript({ demo, spec, focus: boxes.current, options, repo: project.repo, branch: ctx.workspace.branch, commit: branch?.head ?? '' }));
      }
      setStage(stage + 1);
    }, wait);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stage]);

  // The preview shows the step being captured, with what the close-up frames.
  const rects = useNodeRects(frame, step.focus ?? [], [shown, stage < 0, scale]);

  const list = useMemo<Step[]>(() => {
    const status = (i: number): Step['status'] => (stage > i ? 'done' : stage === i ? 'running' : 'todo');
    const live = options.mode === 'live';
    return [
      ...demo.steps.map((s, i): Step => ({ id: s.id, label: `${live ? 'Record' : 'Capture'} step ${i + 1} of ${n}`, detail: `${s.title || 'Untitled'} · ${stepPlace(spec, s)}`, status: status(i), meta: status(i) === 'done' ? (s.focus?.length ? `${s.focus.length} in focus` : 'whole screen') : undefined })),
      { id: 'narrate', label: `Narrate ${n + (options.intro ? 1 : 0)} scenes`, detail: `${language.label} · ${voice.label}`, status: status(n) },
      { id: 'render', label: `Render ${options.size}`, detail: live ? 'Recordings with the narration over them' : 'Close-ups, captions and chapters', status: status(n + 1) },
    ];
  }, [demo.steps, stage, options, n, spec, language.label, voice.label]);

  const download = () => {
    if (!script) return;
    try {
      const url = URL.createObjectURL(new Blob([scriptText(script)], { type: 'application/json' }));
      const a = document.createElement('a');
      a.href = url;
      a.download = 'script.json';
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 2000);
      toast('Downloaded script.json.', { tone: 'ok', description: `Put it in a work folder and run feature-video on it to render ${outputName(demo, options.size)}.` });
    } catch {
      setShowScript(true);
      toast('The download did not start. The script is shown below to copy.', { tone: 'warn' });
    }
  };

  const set = (patch: Partial<VideoOptions>) => setOptions((o) => ({ ...o, ...patch }));
  const honest = 'This prototype writes the real script and simulates the capture and the render. The desktop app runs them with Pyro and feature-video.';

  return (
    <Dialog
      open
      onClose={onClose}
      size="lg"
      dismissable={!running}
      title={`Export "${demo.name}" as a video`}
      description={
        <>
          Rendered from <span className="font-mono text-xs">{ctx.workspace.branch}</span>
          {branch?.head ? <> at <span className="font-mono text-xs">{branch.head}</span></> : null}
          {unsaved > 0 ? `, with ${unsaved === 1 ? '1 unsaved change' : `${unsaved} unsaved changes`}` : ''}.
        </>
      }
      footerStart={stage < 0 ? `${n} ${n === 1 ? 'step' : 'steps'} · ${clock(seconds)} from the narration` : honest}
      footer={
        stage < 0 ? (
          <>
            <Button variant="ghost" onClick={onClose}>Cancel</Button>
            <Button variant="primary" icon={Film} disabled={silent.length > 0} onClick={() => { boxes.current = []; setScript(null); setStage(0); }}>Export</Button>
          </>
        ) : done ? (
          <>
            <Button variant="ghost" onClick={() => setStage(-1)}>Export again</Button>
            <Button onClick={onClose}>Close</Button>
          </>
        ) : (
          <Button variant="ghost" onClick={() => setStage(-1)}>Stop</Button>
        )
      }
    >
      {stage < 0 ? (
        <div className="flex flex-col gap-4">
          <div role="radiogroup" aria-label="Kind of video" className="grid grid-cols-2 gap-2">
            {VIDEO_MODES.map((m) => {
              const on = m.value === options.mode;
              const Icon = m.value === 'stills' ? Camera : MonitorPlay;
              return (
                <button key={m.value} type="button" role="radio" aria-checked={on} aria-label={m.label} onClick={() => set({ mode: m.value as VideoMode })} className={cn('flex flex-col gap-1 rounded-md border p-3 text-left', on ? 'border-blue bg-blue-soft' : 'border-line hover:border-line-strong hover:bg-hover')}>
                  <span className="flex items-center gap-2 text-sm font-semibold text-ink">
                    <Icon className={cn('size-4', on ? 'text-blue-ink' : 'text-muted')} aria-hidden />
                    {m.label}
                    <span className="ml-auto font-mono text-2xs font-normal text-muted">{m.value === 'stills' ? 'feature-video' : 'Pyro screencast'}</span>
                  </span>
                  <span className="text-xs text-muted">{m.text}</span>
                </button>
              );
            })}
          </div>
          <div className="grid grid-cols-3 gap-3">
            <Field label="Language" hint="The language the narration is written in.">
              <Select value={options.lang} onChange={(code) => set({ lang: code, voice: (LANGUAGES.find((l) => l.code === code) ?? LANGUAGES[0]).voices[0].id })} options={LANGUAGES.map((l) => ({ value: l.code, label: l.label }))} />
            </Field>
            <Field label="Voice">
              <Select value={voice.id} onChange={(id) => set({ voice: id })} options={language.voices.map((v) => ({ value: v.id, label: v.label }))} />
            </Field>
            <Field label="Size" hint={VIDEO_SIZES.find((s) => s.value === options.size)?.pixels}>
              <Segmented block aria-label="Video size" value={options.size} onChange={(v: VideoSize) => set({ size: v })} options={VIDEO_SIZES.map((s) => ({ value: s.value, label: s.label }))} />
            </Field>
          </div>
          <Checkbox checked={options.intro} onChange={(intro) => set({ intro })} label="Start with a title card" description={demo.description?.trim() ? `"${demo.name}" with "${demo.description.trim()}" under it.` : `"${demo.name}". Add a line about the demo in the step pane to show under it.`} />
          {silent.length > 0 && (
            <Banner tone="warn" title="Some steps have no narration." action={<Button size="sm" onClick={() => { onOpenStep(demo.steps[silent[0]].id); onClose(); }}>Go to step {silent[0] + 1}</Button>}>
              A video is timed by what is said. Write the narration of {silent.length === 1 ? 'step' : 'steps'} {silent.map((i) => i + 1).join(', ')} first.
            </Banner>
          )}
          <Banner tone="info">{honest}</Banner>
        </div>
      ) : (
        <div className="flex gap-4">
          <div className="flex min-w-0 flex-1 flex-col gap-3">
            <Progress value={Math.min(stage, n + 2)} max={n + 2} label="Exporting the video" tone={done ? 'ok' : 'blue'} />
            <div className="max-h-[300px] overflow-auto scroll-thin pr-1"><Steps compact steps={list} /></div>
          </div>
          <div className="flex w-[312px] shrink-0 flex-col gap-2">
            <div className="relative overflow-hidden rounded-md border border-line bg-canvas" style={{ width: PREVIEW.width, height: PREVIEW.height }} aria-hidden>
              <div className="absolute left-1/2 top-1/2" style={{ width: VIEWPORTS[vp].width * scale, height: VIEWPORTS[vp].height * scale, transform: 'translate(-50%, -50%)' }}>
                {walked[shown] && (
                  <Screen frame={frame} spec={spec} rows={rows} route={step.route} state={stateOf(step)} viewport={vp} moment={walked[shown].start} scale={scale} reveal={step.focus} revealKey={shown}>
                    <FocusLayer rects={rects} mode={capturing >= 0 || demo.overlay !== 'none' ? (demo.overlay === 'spotlight' ? 'spotlight' : 'outline') : 'none'} />
                  </Screen>
                )}
              </div>
            </div>
            <p className="text-xs text-muted">
              {capturing >= 0 ? <>Step {capturing + 1}: {step.title || 'Untitled'}. The ring is what the close-up frames.</> : done ? 'Every step is in the script, with where its close-up is.' : 'The picture is done. Putting the video together.'}
            </p>
          </div>
        </div>
      )}

      {done && script && (
        <div className="mt-4 flex flex-col gap-2">
          <div className="flex items-center gap-3 rounded-md border border-ok-line bg-ok-soft px-3 py-2.5" data-export-result="">
            <FileVideo className="size-5 shrink-0 text-ok-ink" aria-hidden />
            <div className="flex min-w-0 flex-1 flex-col">
              <span className="truncate font-mono text-sm font-medium text-ink">{script.studio.output}</span>
              <span className="text-xs text-muted">{clock(script.studio.seconds)} · {options.size} · {script.scenes.length} scenes · {language.label}, {voice.label}</span>
            </div>
            <Button onClick={() => setShowScript((s) => !s)}>{showScript ? 'Hide script' : 'Show script'}</Button>
            <Button variant="primary" icon={Download} onClick={download}>Download script.json</Button>
          </div>
          {showScript && <CodeBlock title="script.json" code={scriptText(script)} maxHeight={220} />}
        </div>
      )}
    </Dialog>
  );
}
