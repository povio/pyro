# Pyro Studio: the presentation site

A few static pages that explain Pyro Studio to stakeholders and link to the working app
(`apps/studio`). No build step: the pages are plain HTML with inline CSS and JS, and they make
no requests to other hosts.

## What each file is

| File | What it is |
|---|---|
| `index.html` | Presentation: what the product is, the idea, the modes, the roles, a walk-through |
| `model.html` | How it works: the model as a page (`model.md` with diagrams) |
| `plan.html` | Plan & architecture: the layers, the adapters, the engine, phases 1 to 15 (from `../design-tool.md`) |
| `stories.html` | User stories with videos. **Generated**, do not edit by hand |
| `model.md` | The model. The authority for words and rules |
| `user-stories.md` | The 22 stories. The source of `stories.html` |
| `img/` | Screenshots of the app, 1440 × 900, JPEG |
| `fonts/` | Inter and JetBrains Mono (latin, variable), so the pages need no font service |
| `videos/` | One video and poster per story. `manifest.json` lists the exact file names |
| `tools/build-stories.ts` | Writes `stories.html` and `videos/manifest.json` from `user-stories.md` |
| `tools/sync-chrome.ts` | Copies the shared header, footer and base styles from `index.html` into `model.html` and `plan.html` |
| `home.html`, `overview.html`, `build.html`, `product.html`, `studio.html`, `e2e.html`, `backend.html` | Redirects from the first prototype's pages to the matching place in the app |
| `legacy/` | The first prototype (six separate pages, their scripts, two demo videos and its 13 story videos). A reference for features and look only. Not part of the site |

## How the site is assembled

The site is this folder plus the built app:

```
index.html  model.html  plan.html  stories.html     the pages
home.html  overview.html  build.html  ...            the redirects
img/  fonts/                                         what the pages load
videos/                                              story videos (or on the video sites, see below)
app/                                                 the built app, copied in
```

1. Build the app: `cd apps/studio && bun run build`.
2. Copy the build output to `app/` next to the pages, so that `app/index.html` exists.
   `app/` is not kept in this folder; it is added when the site is assembled.
3. Serve or deploy the folder. `legacy/` can be left out.

Every "Open the app" and "Try it in the app" link points to `app/index.html#/...`.

To look at the pages locally with the app:

```sh
mkdir -p /tmp/studio-site && cp -R apps/studio/dist /tmp/studio-site/app
cp docs/plans/studio/*.html /tmp/studio-site/
cp -R docs/plans/studio/img docs/plans/studio/fonts docs/plans/studio/videos /tmp/studio-site/
python3 -m http.server 5261 --bind 127.0.0.1 --directory /tmp/studio-site
```

## Regenerating the stories page

```sh
bun docs/plans/studio/tools/build-stories.ts
```

It reads `user-stories.md` and writes `stories.html` and `videos/manifest.json`. Per story it
takes the id and title, the "As a" line, the Workspace line, the numbered steps and "Shows that".

- **Start addresses.** "Try it in the app" opens the address of the story's first step. The
  table is `START` in the script. The build fails when a story has no entry, so a new story
  needs one line there.
- **Video names.** A video is `<id>.mp4` with the poster `<id>.jpg`, where the id is the story
  id plus the title up to the first colon, bracket or comma, in lower case with dashes:
  `p1-start-the-day`, `w6-main-moved`. Changing a story's title changes its video name;
  `videos/manifest.json` always has the current list.
- **Where videos load from.** Next to the page, from `videos/`. When the page is served from a
  host ending in `robodev.povio.dev`, from
  `https://pyro-studio-videos-<group>.robodev.povio.dev/videos/`, where the group is `product`
  (P), `design` (D), `dev` (V), `qa` (Q and S), `branches-a` (W1 to W5) or `branches-b`
  (W6 to W9).
- **Missing videos.** A story whose video is not there yet shows "Video is being recorded".

## Changing the header, the footer or the shared styles

Edit them in `index.html`, between the `chrome:head`, `chrome:nav` and `chrome:foot` comments.
Then copy them to the other pages:

```sh
bun docs/plans/studio/tools/sync-chrome.ts      # model.html and plan.html
bun docs/plans/studio/tools/build-stories.ts    # stories.html
```

## Screenshots

Taken from the built app with Pyro at 1440 × 900, with agent speed set to paused in the avatar
menu so the pictures are stable, then converted with
`sips -s format jpeg -s formatOptions 82 in.png --out img/name.jpg`. Every image on a page has
alt text that says what the screen shows.

## Rules for the words

Plain language, short sentences, sentence-case headings. Use the model's words exactly:
workspace, Save, Share, Sign off, Update from main. No dates, durations or effort estimates.
The product is Pyro Studio, an ABE (Agentic Builder Environment): lead with that. It is not tied to one app template and is not a website builder.
