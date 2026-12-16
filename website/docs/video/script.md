# Script Format & SDK

`pyro video` accepts either a directory containing `script.json` or a direct path to any JSON script file:

```sh
pyro video path/to/script.json [options]
```

## JSON schema

You can write `script.json` either as a full config object or as a compact array of scenes.

```json
{
  "title": "Commercial Party Templates",
  "name": "commercial-templates",
  "resolution": "fhd",
  "fps": 30,
  "workers": 4,
  "tts": {
    "provider": "auto",
    "voice": "am_michael",
    "speed": 1.28
  },
  "scenes": [
    {
      "card": "Commercial Party Templates",
      "sub": "Default counterparties & checks",
      "text": "Walk through how commercial party templates apply default terms automatically."
    },
    {
      "url": "http://localhost:3000/templates",
      "selector": ".focus-panel",
      "page": "templates",
      "step": "1 · Template Scope",
      "text": "Each template scopes counterparties and mandatory operational checks by office."
    },
    {
      "shot": "s2",
      "region": [1920, 560, 4960, 1440],
      "radius": 48,
      "page": "templates",
      "step": "2 · Mandatory Checks",
      "text": "Attached checks remain required until every document is verified."
    }
  ]
}
```

### Top-level fields

| Field | Default | Description |
| --- | --- | --- |
| `title` | `name` | Title written to MP4 metadata. |
| `name` | `"walkthrough"` | Base filename for `<name>.mp4`. |
| `resolution` | `"fhd"` | `"fhd"` (`1920×1080`, default), `"qhd"` / `"1440p"` (`2560×1440`), or `"4k"` (`3840×2160`). |
| `fps` | `30` | Output frame rate. |
| `drift` | `0.06` | Subtle close-up zoom drift (`0` enables static-frame deduplication during holds). |
| `workers` | `min(8, CPUs)` | Parallel Pyro browser/render connections and chunk workers. |
| `theme` | neutral dark | `{ background, text, accent, dim, font }` CSS overrides for canvas, captions, and spotlight dim. |
| `tts` | `{ provider: "auto" }` | TTS configuration ([see TTS & caching](/video/tts)). |
| `also1440p` | `false` | When `resolution` is `"4k"`, also encodes `<name>-1440p.mp4` capped under 19.5 MB. |
| `scenes` | required | Ordered array of title cards and shot scenes. |

### Scene fields

**Title card scene (`card`):**

| Field | Description |
| --- | --- |
| `card` | Main title heading. |
| `sub` | Optional subtitle line. |
| `logo` | Optional image path (`png`/`svg`/`jpg`) shown above the heading (none by default; `mascot` also accepted). |
| `text` | Narration & caption text. |

**UI shot scene (live `url` or static `shot`):**

| Field | Default | Description |
| --- | --- | --- |
| `url` | — | Live page URL captured at `captureDsf` before rendering frames. |
| `selector` | — | CSS selector used to auto-measure `region` and `radius` during live capture. |
| `viewport` | `{ width: 1512, height: 882 }` | CSS viewport for live capture. |
| `captureDsf` | `4` | Device scale factor for live capture (`4` → `6048×3528` 6K). |
| `waitMs` | `0` | Optional extra settle delay after navigation during live capture. |
| `shot` | auto for `url` | Prefix for static assets `shots/<shot>-full.{jpg,png}` and `shots/<shot>-zoom.png`. |
| `region` | auto for `selector` | `[x0, y0, x1, y1]` target rectangle in full-shot pixels. |
| `radius` | auto or `6` | Corner radius in full-shot pixels for the spotlight cutout and close-up overlay. |
| `page` | `shot` | Consecutive scenes sharing the same `page` pan smoothly between close-ups instead of zooming out. |
| `step` | — | Label shown bottom-left (`N · Title`) and converted to an MP4 chapter (`N. Title`). |
| `text` | required | Narration text & sentence-synced captions. |
| `duration` | auto | Explicit duration in seconds (used when `tts.provider === "none"`). |

## CLI flags

```sh
pyro video <script.json|workdir> [options]
  --out <file.mp4>          output MP4 file path
  --name <name>             output base filename
  --title <title>           MP4 metadata title
  --resolution <preset>     fhd (default) | qhd | 1440p | 4k
  --fps <n>                 frame rate (default 30)
  --drift <n>               close-up zoom drift (default 0.06; 0 enables static-frame dedup)
  --workers <n>             parallel Pyro render workers
  --tts <provider>          auto | kokoro | edge | none
  --voice <name>            TTS voice name
  --speed <n>               Kokoro speed multiplier (default 1.28)
  --rate <pct>              Edge-TTS rate string (default +4%)
  --no-cache                bypass the content-hash TTS cache
  --also-1440p              also write <name>-1440p.mp4 when rendering 4k
  --bin <path>              path to the pyro native binary
```

## Programmatic SDK (`@povio/pyro/video`)

```ts
import { renderVideo } from '@povio/pyro/video';

const result = await renderVideo({
  input: './docs/videos/checkout/script.json',
  resolution: 'fhd',
  tts: { provider: 'auto', speed: 1.28 },
});

console.log(result.outputPath, result.durationSec, result.chapters);
```
