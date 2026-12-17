# Feature-Video Agent Skill

Give your coding agent (`Claude Code`, `Cursor`, `Codex`, `Antigravity`, etc.) the **`feature-video`** skill so it can explore a feature in your app, write a `script.json`, capture 6K screenshots, and render a narrated FHD walkthrough MP4 with `pyro video`.

## Download & install

- **Skill archive:** <a href="/skills/feature-video/feature-video.zip" download="feature-video.zip">Download `feature-video.zip`</a>
- **Skill markdown:** <a href="/skills/feature-video/SKILL.md" target="_blank">View `SKILL.md`</a> · <a href="/skills/feature-video/references/capture.md" target="_blank">View `references/capture.md`</a>

Install directly into your project or global skills folder:

::: code-group

```sh [Project (.agents/skills)]
mkdir -p .agents/skills/feature-video/references
curl -fsSL https://pyro.povio.com/skills/feature-video/SKILL.md -o .agents/skills/feature-video/SKILL.md
curl -fsSL https://pyro.povio.com/skills/feature-video/references/capture.md -o .agents/skills/feature-video/references/capture.md
```

```sh [Zip download]
mkdir -p .agents/skills
curl -fsSL https://pyro.povio.com/skills/feature-video/feature-video.zip -o /tmp/feature-video.zip
unzip -o /tmp/feature-video.zip -d .agents/skills/
```

:::

## Example prompt

> Use `feature-video` to create a narrated walkthrough of the Checkout Approval flow and save the script under `docs/videos/checkout-approval/`.

The agent will:
1. Inspect the feature in your app/docs and plan 4–7 logical steps.
2. Author `docs/videos/checkout-approval/script.json` (using live 6K `url` + `selector` capture or `pyro profile` shots for authenticated pages).
3. Run `bunx @povio/pyro video docs/videos/checkout-approval/script.json` to render the narrated FHD MP4 with chapters.
4. Extract preview frames to verify close-up framing, rounded spotlight borders, and caption timing.

Whenever the UI changes later, re-run `bunx @povio/pyro video docs/videos/checkout-approval/script.json` to regenerate the video in seconds.
