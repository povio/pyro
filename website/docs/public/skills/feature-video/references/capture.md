# Capturing 6K Source Shots for `pyro video`

`pyro video` outputs **1920x1080 (FHD)** by default while zooming into **6K-resolution source captures** (`6048x3528`, `deviceScaleFactor: 4`). Because close-ups are still downsampled into the 1080p stage, zoomed-in text and UI borders stay razor-sharp.

## Option A: Automatic live 6K capture in `script.json`

For local dev servers, static builds, or public pages, add `"url"` and `"selector"` directly on a scene:

```json
{
  "url": "http://localhost:3000/dashboard",
  "selector": "[data-testid='todos-panel']",
  "viewport": { "width": 1512, "height": 882 },
  "captureDsf": 4,
  "waitMs": 300,
  "step": "1 · Mandatory To-Dos",
  "text": "Review all mandatory checks before closing the position."
}
```

When `pyro video` runs:
1. It opens a `1512x882` viewport at `deviceScaleFactor: 4` (`6048x3528` pixels).
2. It scrolls `selector` into view, measures its `getBoundingClientRect()` and `borderTopLeftRadius`, and computes `region` and `radius` automatically (`CSS px * 4`).
3. It saves `shots/<shot>-full.jpg` and a native-resolution `shots/<shot>-zoom.png` clip before rendering frames.

## Option B: Pre-captured 6K shots for authenticated apps

If the app requires login, capture high-DPI screenshots once (or via a `pyro profile` session) and save them under `shots/`:

- `shots/<shot>-full.jpg` (or `.png`) — full viewport capture at `deviceScaleFactor: 4` (`6048x3528` for a `1512x882` viewport).
- `shots/<shot>-zoom.png` — exact native-resolution PNG crop of the highlighted region (`[x0, y0, x1, y1]` in full-shot pixels).

Using `pyro` CLI with a stored identity:

```sh
# One-time human sign-in
pyro profile login qa --url https://app.example.com

# Capture a 6K full viewport screenshot
pyro --profile qa --viewport 1512x882 --device-scale-factor 4 open https://app.example.com/positions/42
pyro screenshot shots/s1-full.png
pyro screenshot shots/s1-zoom.png --element ".mandatory-todos-panel"
pyro close
```

Then read the element's bounding box (`pyro get box ".mandatory-todos-panel"`) and multiply `x`, `y`, `x + width`, `y + height`, and CSS `border-radius` by `4` to set `"region"` and `"radius"` in `script.json`.
