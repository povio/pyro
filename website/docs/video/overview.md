# Walkthrough Videos (`pyro video`)

Generate narrated, sentence-captioned **1080p FHD** walkthrough MP4s directly from a declarative `script.json` using Pyro — no Playwright, no Chromium download, and no manual screenshot loops.

Store `script.json` alongside your app or docs, and re-run a single command locally whenever the UI or narration copy changes.

## How it works

1. **6K close-ups → sharp FHD output:** Live captures (`url` + `selector`) grab the full-page background at 2K (`3024×1764`) and the target close-up at 6K (`deviceScaleFactor: 4`), automatically measuring the element's bounding box and `border-radius`. Close-ups downsample into the `1920×1080` stage with crisp text and rounded spotlight borders, while keeping per-frame sampling fast. Opt-in `qhd` (`2560×1440`) and `4k` (`3840×2160`) presets are also available.
2. **In-process raw `yuv420p` streaming:** Instead of taking thousands of JPEG screenshots over CDP, Pyro steps each frame via a pre-compiled page stepper, writes raw `yuv420p` pixels directly across worker threads, and encodes + muxes H.264 + Opus MP4 natively via `pyro-media` (`OpenH264` + `opus-pure` + ISO BMFF muxer) — **zero `ffmpeg` or `ffprobe` install required**.
3. **Multi-core chunk parallelism:** Scenes are split into frame chunks and rendered concurrently across independent Pyro browser/render connections (`PYRO_RASTER_THREADS=0`), then encoded natively with crossfades and fade-in/out into the final MP4.
4. **Local Kokoro TTS + Edge-TTS fallback:** Narration runs locally via `kokoro-js` by default (with Edge-TTS as an automatic fallback or explicit `--tts edge` option) and caches each sentence by SHA-256 hash in `.pyro-tts-cache`, so UI-only re-renders skip TTS in **0s**.

## Quick start

Zero external video tools (`ffmpeg`, `ffprobe`, Playwright, Chromium) are needed. Optionally install `kokoro-js` for offline local voice synthesis:

```sh
# Optional: offline neural TTS (otherwise Edge-TTS or --tts none is used)
npm install kokoro-js
```

Create a `script.json`:

```json
{
  "title": "Mandatory To-Dos",
  "name": "mandatory-todos",
  "resolution": "fhd",
  "scenes": [
    {
      "card": "Mandatory To-Dos",
      "sub": "Position close checks",
      "text": "Learn how mandatory checklist items prevent closing a position early."
    },
    {
      "url": "http://localhost:3000/positions/42",
      "selector": ".mandatory-todos-panel",
      "page": "position-detail",
      "step": "1 · Mandatory To-Dos",
      "text": "Open the position detail screen to inspect pending checks. Required items keep the close button locked until verified."
    }
  ]
}
```

Run it with `bunx` or `npx`:

```sh
bunx @povio/pyro video script.json
```

Pyro outputs `mandatory-todos.mp4` (`1920×1080`, 30 fps, H.264 + Opus).

## Next steps

- [Script format & SDK](/video/script) — full `script.json` schema, panning across close-ups, resolution presets, and `@povio/pyro/video`
- [TTS & caching](/video/tts) — Kokoro local voice tuning, Edge-TTS option/fallback, and content-hash caching
- [Feature-video AI agent skill](/video/skill) — download `feature-video.zip` or `SKILL.md` so coding agents can generate walkthroughs automatically
