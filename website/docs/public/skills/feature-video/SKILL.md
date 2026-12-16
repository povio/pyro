---
name: feature-video
description: Create and re-render narrated, subtitled walkthrough videos (1080p FHD MP4 with chapters, sourced from 6K UI captures) using Pyro (`pyro video`). Use when the user asks for a video, screencast, walkthrough, or feature demo of a web app, or wants to keep repo-tracked video scripts up to date when the UI changes.
---

# Feature Walkthrough Video

Generate crisp, narrated, sentence-captioned walkthrough videos from a declarative `script.json` using [`@povio/pyro`](https://www.npmjs.com/package/@povio/pyro).

Each step opens on the full screen, smoothly eases into a 6K-backed close-up of the target element, dims the surroundings along the element's exact rounded border, and burns in sentence-synced captions. Consecutive scenes with the same `page` key pan smoothly from one close-up to the next.

Because `script.json` lives in your repository, you can re-render walkthroughs locally whenever the UI or copy changes.

## Prerequisites

- **Node.js 22+ or Bun** (`bunx @povio/pyro video ...` or `npx @povio/pyro video ...`) — no `ffmpeg`, `ffprobe`, Playwright, or Chromium required; Pyro encodes H.264 + Opus MP4 natively.
- **Narration (default offline, or cloud fallback):**
  - **Kokoro (recommended local TTS):** `npm install kokoro-js` (runs offline, ~90 MB q8 model cached after first run, `am_michael` at `1.28x` speed).
  - **Edge-TTS (cloud fallback / explicit option):** `uvx edge-tts` or `edge-tts` (`en-US-AndrewNeural` at `+4%`), selected automatically if `kokoro-js` is absent or explicitly via `--tts edge`.

## Workflow

1. **Learn the feature** from the live UI, docs, and source code. Narrate only observed behavior.
2. **Plan 4–7 steps**, starting from how a user reaches the feature (navigation -> target screen -> feature actions). Write 2–3 plain sentences per step (~30–40 words, 10–18 seconds). Two scenes can share the same `step` label (for example before and after an action).
3. **Write `script.json`** in a repo directory (e.g. `docs/videos/my-feature/script.json`).

   You can use **live 6K Pyro capture** (`url` + `selector`, where Pyro automatically captures at `6048x3528` and measures `region` and `border-radius`), **pre-captured 6K screenshots** in `shots/`, or mix both:

   ```json
   {
     "title": "Position Groups & Mandatory To-Dos",
     "name": "position-groups",
     "resolution": "fhd",
     "tts": {
       "provider": "auto",
       "voice": "am_michael",
       "speed": 1.28
     },
     "scenes": [
       {
         "card": "Position Groups & To-Dos",
         "sub": "How mandatory checks work",
         "text": "Learn how position groups enforce mandatory checklist items before closing a position."
       },
       {
         "url": "http://localhost:3000/positions/42",
         "selector": ".mandatory-todos-panel",
         "page": "position-detail",
         "step": "1 · Mandatory To-Dos",
         "text": "Open the position detail view to review mandatory checklist items. Required checks block closing until every attachment is verified."
       },
       {
         "shot": "s2",
         "region": [1920, 560, 4960, 1440],
         "radius": 48,
         "page": "position-detail",
         "step": "2 · Confirm Settlement",
         "text": "Once every item is marked complete, the close action becomes available immediately."
       }
     ]
   }
   ```

   For static shots, place `shots/<shot>-full.jpg` (or `.png`) and `shots/<shot>-zoom.png` alongside `script.json`. Coordinates in `region` are `[x0, y0, x1, y1]` in full-shot pixels, and `radius` is the corner radius in full-shot pixels (e.g. CSS `12px * 4 = 48` for 6K captures).

   Title cards (`card`) show centered typography on a neutral dark gradient by default (no logo or mascot image unless you explicitly pass `"logo": "path/to/logo.png"`). You can customize colors and typography via a top-level `"theme": { "background", "text", "accent", "dim", "font" }` block.

   See [references/capture.md](references/capture.md) for authenticated capture workflows using `pyro profile` and `pyro screenshot`.

4. **Render the MP4:**

   ```sh
   bunx @povio/pyro video docs/videos/my-feature/script.json
   ```

   Pyro synthesizes narration (with content-hash caching in `.pyro-tts-cache` so UI-only re-renders skip TTS in 0s), captures any live 6K shots, splits frames across CPU cores using raw `yuv420p` streams, and writes `<name>.mp4` (FHD 1920x1080 with chapters).

5. **Inspect before sharing (optional):**
   Extract a couple of frames if you have `ffmpeg` installed (`ffmpeg -y -ss 8 -i <name>.mp4 -frames:v 1 check.png`) or open `<name>.mp4` directly to verify close-up framing, rounded spotlight borders, crisp text, and caption sync.

## Narration and pacing rules

- **Pan within the same screen:** Give consecutive scenes on the same view the same `"page"` key so the camera pans directly from one close-up to the next instead of zooming out and back in.
- **Avoid raw punctuation symbols** in narration text (`·`, `/`, `—`) because TTS engines may pause awkwardly or speak them literally.
- **Keep steps focused:** ~10–18 seconds per step. Trim extra words instead of cranking TTS speed past `1.35`.
- **Keep step labels in `N · Title` format:** Pyro converts them into MP4 chapter titles (`N. Title`).
