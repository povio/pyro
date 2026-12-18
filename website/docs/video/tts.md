# Narration, TTS & Caching

`pyro video` supports local neural TTS (**Kokoro**), cloud TTS (**Edge-TTS**), and silent caption-only renders, with content-hash caching across runs.

## Providers

| Provider | Flag | Requirements | Default Voice & Pace | Best for |
| --- | --- | --- | --- | --- |
| `auto` (default) | `--tts auto` | `kokoro-js`, else `edge-tts`/`uvx` | Kokoro first, Edge fallback | Repo scripts that work offline or online |
| `kokoro` | `--tts kokoro` | `npm install kokoro-js` | `am_michael`, `speed: 1.28` | Deterministic offline re-runs |
| `edge` | `--tts edge` | `edge-tts` or `uvx` + network | `en-US-AndrewNeural`, `rate: "+4%"` | Zero-model cloud synthesis |
| `none` | `--tts none` | Built-in | Silent audio + timed captions | CI smoke tests & visual previews |

## Kokoro (local & offline)

Kokoro runs an 82M-parameter ONNX model (`onnx-community/Kokoro-82M-v1.0-ONNX`, `q8`) locally via `kokoro-js`. After the first run caches the ~90 MB weights, model load takes under 0.3s and works completely offline.

- **Recommended pace:** Kokoro's `1.0` base rate speaks slower than cloud voices; Pyro defaults to `speed: 1.28` with a `0.10s` gap between sentences so narration matches crisp product walkthrough pacing.
- **Exact sentence sync:** Pyro synthesizes each sentence individually, reads exact WAV durations natively, concatenates the PCM tracks in-process, and generates matching `.srt` timestamps for the burned-in captions.

```json
{
  "tts": {
    "provider": "kokoro",
    "voice": "am_michael",
    "speed": 1.28,
    "gap": 0.1
  }
}
```

## Edge-TTS (explicit option & fallback)

When `provider` is `"auto"` and `kokoro-js` is not installed, Pyro automatically falls back to `edge-tts` (or `uvx edge-tts`). You can also force Edge-TTS explicitly:

```sh
pyro video script.json --tts edge --voice en-US-AndrewNeural --rate +4%
```

## Content-hash caching (0s TTS on UI re-renders)

Every synthesized sentence (for Kokoro) or scene (for Edge-TTS) is cached in `<workdir>/.pyro-tts-cache` keyed by the SHA-256 hash of `(provider, voice, speed/rate, text)`.

- When you update your app's UI and re-run `pyro video script.json` without changing the narration text, TTS completes from cache in **~0s**.
- Only the edited sentences are re-synthesized when you tweak a script line.
- Pass `--no-cache` (or `"noCache": true`) to force fresh synthesis.
