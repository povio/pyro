// Builds stories.html and videos/manifest.json from user-stories.md.
// Run from anywhere:  bun docs/plans/studio/tools/build-stories.ts
//
// The stories are never edited in the HTML: change user-stories.md and run this again.
// The header, the footer and the base styles come from index.html (the chrome blocks),
// so the stories page always matches the other pages.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { chromeBlock } from './sync-chrome.ts';

const dir = join(import.meta.dir, '..');

// The groups, in page order. `title` must match the "## " heading in user-stories.md.
const GROUPS = [
  { key: 'product', title: 'Product', colour: '--pm' },
  { key: 'design', title: 'Design', colour: '--de' },
  { key: 'development', title: 'Development', colour: '--dv' },
  { key: 'qa', title: 'QA', colour: '--qa' },
  { key: 'getting-started', title: 'Getting started', colour: '--st' },
  { key: 'branches', title: 'Working across branches', colour: '--wx' },
] as const;

// Where each story starts in the app: the address of its first step.
// Keep this table in step with user-stories.md; the build fails when a story has no entry.
const START: Record<string, string> = {
  P1: '#/p/acme-web/overview',
  P2: '#/p/acme-web/overview',
  P3: '#/p/acme-web/overview',
  D1: '#/p/acme-web/w/acme-142/design',
  D2: '#/p/acme-web/w/main/design',
  D3: '#/p/acme-web/w/acme-142/design',
  D4: '#/p/acme-web/w/acme-142/demo',
  V1: '#/p/acme-web/w/acme-151/build',
  V2: '#/p/acme-web/overview',
  V3: '#/p/acme-web/w/acme-151/backend',
  Q1: '#/p/acme-web/w/main/test',
  Q2: '#/p/acme-web/w/acme-151/build/brief',
  S1: '#/',
  W1: '#/p/acme-web/w/acme-151/design',
  W2: '#/p/acme-web/w/main/design',
  W3: '#/p/acme-web/w/main/design',
  W4: '#/p/acme-web/overview',
  W5: '#/p/acme-web/w/acme-151/design',
  W6: '#/p/acme-web/overview',
  W7: '#/p/acme-web/overview',
  W8: '#/p/acme-web/w/acme-142/build',
  W9: '#/p/acme-web/w/acme-142/backend',
};

// Which video site holds a story's video when the page is served from *.robodev.povio.dev.
// One upload is limited to about 20 MB, so a site holds at most three videos of up to 6 MB.
const VIDEO_GROUPS: Record<string, string[]> = {
  'product': ['P1', 'P2'],
  'product-b': ['P3'],
  'design': ['D1', 'D2', 'D3'],
  'design-b': ['D4'],
  'dev': ['V1', 'V2'],
  'dev-b': ['V3'],
  'qa': ['Q1', 'Q2'],
  'qa-b': ['S1'],
  'branches-a': ['W1', 'W2', 'W3'],
  'branches-b': ['W4', 'W5', 'W6'],
  'branches-c': ['W7', 'W8'],
  'branches-d': ['W9'],
};
function videoGroup(id: string): string {
  for (const [group, ids] of Object.entries(VIDEO_GROUPS)) if (ids.includes(id)) return group;
  throw new Error(`No video group for story ${id}`);
}

// "P1" + "Start the day: what is waiting for me" -> "p1-start-the-day".
// The slug is the title up to the first colon, bracket or comma.
function videoId(id: string, title: string): string {
  const head = title.split(/[:(,]/)[0];
  const slug = head
    .toLowerCase()
    .replace(/['’]/g, '')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return `${id.toLowerCase()}-${slug}`;
}

type Story = { id: string; title: string; group: (typeof GROUPS)[number]; as: string; workspace: string; steps: string[]; shows: string };

function parse(md: string): Story[] {
  const stories: Story[] = [];
  let group: (typeof GROUPS)[number] | null = null;
  let cur: Story | null = null;
  for (const raw of md.split('\n')) {
    const line = raw.trim();
    if (line.startsWith('## ')) {
      group = GROUPS.find((g) => g.title === line.slice(3).trim()) ?? null;
      cur = null;
      continue;
    }
    const head = line.match(/^### ([A-Z]\d+) · (.+)$/);
    if (head) {
      if (!group) throw new Error(`Story ${head[1]} is under a heading that is not a known group`);
      cur = { id: head[1], title: head[2], group, as: '', workspace: '', steps: [], shows: '' };
      stories.push(cur);
      continue;
    }
    if (!cur) continue;
    const step = line.match(/^\d+\. (.+)$/);
    if (/^\*As .+\*$/.test(line)) cur.as = line.slice(1, -1);
    else if (line.startsWith('**Workspace:**')) cur.workspace = line.slice('**Workspace:**'.length).trim();
    else if (line.startsWith('**Shows that:**')) cur.shows = line.slice('**Shows that:**'.length).trim();
    else if (step) cur.steps.push(step[1]);
  }
  for (const s of stories) {
    if (!s.as || !s.workspace || !s.shows || s.steps.length === 0) throw new Error(`Story ${s.id} is missing a part (As a, Workspace, steps or Shows that)`);
    if (!START[s.id]) throw new Error(`Story ${s.id} has no start address: add it to START in build-stories.ts`);
  }
  for (const id of Object.keys(START)) if (!stories.some((s) => s.id === id)) throw new Error(`START has ${id}, which is not in user-stories.md`);
  return stories;
}

const esc = (s: string) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
// Inline markdown used by the stories: `code` and **bold**.
const inline = (s: string) => esc(s).replace(/`([^`]+)`/g, '<code>$1</code>').replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>');

const md = readFileSync(join(dir, 'user-stories.md'), 'utf8');
const index = readFileSync(join(dir, 'index.html'), 'utf8');
const stories = parse(md);

const arrow = '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 8h10M9 4l4 4-4 4"/></svg>';

function card(s: Story): string {
  const v = videoId(s.id, s.title);
  return `<article class="story" id="${s.id}" data-video="${v}" data-vgroup="${videoGroup(s.id)}">
  <div class="vid"><video controls preload="none" playsinline poster="videos/${v}.jpg" src="videos/${v}.mp4" aria-label="Video of story ${s.id}: ${esc(s.title)}"></video><div class="vph"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="6" width="13" height="12" rx="2.5"/><path d="M16 10.5 21 8v8l-5-2.500"/></svg><b>No video yet</b><span>${v}.mp4</span></div></div>
  <div class="bd">
    <div class="id">${s.id}</div>
    <h3>${inline(s.title)}</h3>
    <p class="want">${inline(s.as)}</p>
    <p class="ws"><b>Workspace</b> ${inline(s.workspace)}</p>
    <ol>${s.steps.map((t) => `<li>${inline(t)}</li>`).join('')}</ol>
    <p class="shows"><b>Shows that</b> ${inline(s.shows)}</p>
    <div class="acts"><a class="p" href="app/index.html${START[s.id]}">Try it in the app${arrow}</a><a class="dl" href="videos/${v}.mp4" download>Download video</a></div>
  </div>
</article>`;
}

const sections = GROUPS.map((g) => {
  const list = stories.filter((s) => s.group === g);
  return `<section class="group" id="${g.key}" data-group="${g.key}" style="--c:var(${g.colour})">
<h2><i></i>${g.title}<span>${list.length}</span></h2>
<div class="grid">
${list.map(card).join('\n')}
</div>
</section>`;
}).join('\n');

const chips = [`<button type="button" data-k="all" aria-pressed="true" style="--c:var(--fire)">All stories</button>`]
  .concat(GROUPS.map((g) => `<button type="button" data-k="${g.key}" aria-pressed="false" style="--c:var(${g.colour})">${g.title}</button>`))
  .join('');

const html = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Pyro Studio · User stories</title>
<meta name="description" content="${stories.length} user stories for Pyro Studio, each with its workspace, its steps and what it proves.">
<!-- Generated by tools/build-stories.ts from user-stories.md. Do not edit by hand. -->
${chromeBlock(index, 'head')}
<style>
.head{padding-top:clamp(44px,6vw,80px);padding-bottom:10px}
.head h1{font-size:clamp(36px,5.6vw,68px)}
.head h1 span{color:var(--fire)}
.head .lead{margin-top:18px;max-width:66ch}
.how{margin-top:18px;border:1px solid var(--line);border-left:4px solid var(--fire);border-radius:10px;background:var(--bg3);padding:14px 18px;font-size:15.5px;color:var(--mute);max-width:86ch}
.how p{margin:0;max-width:none}.how p+p{margin-top:6px}.how b{color:var(--ink)}
.chips{display:flex;gap:8px;flex-wrap:wrap;margin:26px 0 0}
.chips button{font:inherit;font-size:14px;font-weight:600;color:var(--mute);background:var(--bg3);border:1px solid var(--line);border-radius:99px;padding:7px 14px;cursor:pointer}
.chips button:hover{color:var(--ink)}
.chips button[aria-pressed=true]{color:var(--ink);border-color:var(--c);box-shadow:inset 0 0 0 1px var(--c)}
main.band{padding-top:30px}
.group{margin:0 0 48px}
.group[hidden]{display:none}
.group h2{font-size:26px;letter-spacing:-.025em;margin:0 0 16px;display:flex;align-items:center;gap:10px}
.group h2 i{width:12px;height:12px;border-radius:50%;background:var(--c)}
.group h2 span{font-size:14px;font-weight:600;letter-spacing:0;color:var(--mute)}
.grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:20px;align-items:start}
.story{background:var(--bg3);border:1px solid var(--line);border-radius:16px;overflow:hidden;scroll-margin-top:76px}
.story:target{border-color:var(--c);box-shadow:0 0 0 2px var(--c)}
.vid{aspect-ratio:16/9;background:var(--bg2);border-bottom:1px solid var(--line);position:relative}
.vid video{display:block;width:100%;height:100%;background:var(--bg2);object-fit:contain}
.vph{display:none;position:absolute;inset:0;place-content:center;justify-items:center;gap:6px;text-align:center;color:var(--mute);padding:16px}
.vph svg{width:34px;height:34px;color:var(--c)}
.vph b{color:var(--ink);font-size:16px}
.vph span{font:12.5px "JetBrains Mono",ui-monospace,monospace}
.story.novid video{display:none}
.story.novid .vph{display:grid}
.story.novid .dl{display:none}
.bd{padding:18px 20px 20px}
.id{font:600 12.5px "JetBrains Mono",ui-monospace,monospace;color:var(--c);letter-spacing:.04em}
.story h3{font-size:21px;margin:4px 0 8px}
.want{color:var(--mute);font-style:italic;margin:0 0 12px;font-size:16px}
.ws{font-size:14.5px;margin:0 0 12px;padding:9px 12px;border-radius:8px;background:var(--bg2);max-width:none}
.ws b,.shows b{display:block;font-size:11.5px;letter-spacing:.07em;text-transform:uppercase;color:var(--mute);margin-bottom:2px}
.story ol{margin:0;padding-left:22px;font-size:15px}
.story ol li{margin:6px 0}
.shows{font-size:15px;margin:14px 0 0;padding:10px 0 0 14px;border-left:3px solid var(--c);max-width:none}
.acts{display:flex;gap:10px;margin-top:16px;flex-wrap:wrap}
.acts a{display:inline-flex;align-items:center;gap:6px;font-size:14px;font-weight:600;color:var(--ink);text-decoration:none;border:1px solid var(--line);border-radius:8px;padding:8px 12px;background:var(--bg)}
.acts a:hover{border-color:var(--mute)}
.acts a.p{background:var(--fire);border-color:var(--fire);color:#fff}
.acts a svg{width:14px;height:14px}
@media(max-width:900px){.grid{grid-template-columns:1fr}}
</style>
</head><body data-page="stories">
${chromeBlock(index, 'nav')}

<section class="band head"><div class="in">
  <span class="kicker"><b>${stories.length} stories</b> told on the demo project Acme web</span>
  <h1>What people do in <span>Pyro Studio</span></h1>
  <p class="lead">Real tasks for product, design, development and QA, step by step. Each story names its workspace and ends with the one thing it proves about the product.</p>
  <div class="how">
    <p><b>How to read them.</b> The demo has one seat: the person at the keyboard is always Urban L., a developer. A story for another role is told as "acting as product", "acting as design" or "acting as QA". Each story starts from the demo as first opened, unless its Workspace line says it follows another story.</p>
    <p><b>Videos.</b> Each video is the story walked with real clicks in the app, captured with Pyro and narrated. A story without a video yet says so, and "Try it in the app" opens its first screen.</p>
  </div>
  <div class="chips" id="chips" role="group" aria-label="Show stories for">${chips}</div>
</div></section>

<main class="band"><div class="in" id="list">
${sections}
</div></main>

<script>
(function(){
  // Videos: next to the page, or on the video sites when served from Robodev.
  var remote=/(^|\\.)robodev\\.povio\\.dev$/.test(location.hostname);
  document.querySelectorAll('.story').forEach(function(card){
    var v=card.querySelector('video'),dl=card.querySelector('.dl'),id=card.getAttribute('data-video');
    var base=(remote?'https://pyro-studio-videos-'+card.getAttribute('data-vgroup')+'.robodev.povio.dev/videos/':'videos/')+id;
    if(remote){v.poster=base+'.jpg';v.src=base+'.mp4';dl.href=base+'.mp4'}
    // A missing file shows "No video yet" instead of an empty player.
    v.addEventListener('error',function(){card.classList.add('novid')});
    v.addEventListener('loadedmetadata',function(){card.classList.remove('novid')});
    // preload="none" does not ask for the video, so the poster tells us early. When it is missing,
    // ask for the video's metadata: the player comes back if the video is there after all.
    var probe=new Image();
    probe.onerror=function(){card.classList.add('novid');v.removeAttribute('poster');v.preload='metadata';try{v.load()}catch(e){}};
    probe.src=base+'.jpg';
  });
  // Filter chips, kept in the address so a filtered view can be linked.
  var chips=document.querySelectorAll('#chips button'),groups=document.querySelectorAll('.group');
  function show(k,keep){
    var known=false;groups.forEach(function(g){if(g.getAttribute('data-group')===k)known=true});
    if(!known)k='all';
    groups.forEach(function(g){g.hidden=k!=='all'&&g.getAttribute('data-group')!==k});
    chips.forEach(function(b){b.setAttribute('aria-pressed',String(b.getAttribute('data-k')===k))});
    if(!keep){try{history.replaceState(null,'',k==='all'?location.pathname+location.search:'#'+k)}catch(e){}}
  }
  chips.forEach(function(b){b.addEventListener('click',function(){show(b.getAttribute('data-k'))})});
  var h=decodeURIComponent(location.hash.slice(1));
  if(h&&!document.getElementById(h))h='';
  if(h&&document.getElementById(h).classList.contains('group'))show(h,true);
})();
</script>

${chromeBlock(index, 'foot')}
</body></html>
`;

writeFileSync(join(dir, 'stories.html'), html);

const manifest = {
  note: 'Generated by tools/build-stories.ts from user-stories.md. One video and one poster per story, named <id>.mp4 and <id>.jpg, in this folder. On *.robodev.povio.dev the page loads them from the host of each group.',
  videos: stories.map((s) => {
    const id = videoId(s.id, s.title);
    const group = videoGroup(s.id);
    return { id, story: s.id, title: s.title, group, mp4: `${id}.mp4`, poster: `${id}.jpg`, host: `https://pyro-studio-videos-${group}.robodev.povio.dev/videos/`, start: `app/index.html${START[s.id]}` };
  }),
};
mkdirSync(join(dir, 'videos'), { recursive: true });
writeFileSync(join(dir, 'videos', 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');

console.log(`stories.html: ${stories.length} stories in ${GROUPS.length} groups`);
for (const v of manifest.videos) console.log(`  ${v.story.padEnd(3)} ${v.id.padEnd(52)} ${v.group.padEnd(11)} ${START[v.story]}`);
