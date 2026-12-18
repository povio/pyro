/* Pyro Studio spotlight: one Cmd K entry point for search, actions and Ask.
   Include on every page with <script src="spotlight.js" defer></script>.
   Pages talk to it through window.Spotlight:
     Spotlight.open(prefill?)            open, optionally with text in the input
     Spotlight.close()
     Spotlight.registerActions(fn)       fn() => [{id, title, hint?, group?, run}]  (run may return a string to keep the spotlight open with that text)
     Spotlight.registerItems(fn)         fn() => [{id, title, hint?, href?, run?, kw?}]  page Go to items; same id overrides a built-in one
     Spotlight.setContext(fn)            fn() => [{label, value}]  removable chips passed to onAsk
     Spotlight.onAsk(handler)            handler(text, ctx) => {answer, done?, action?, actionLabel?} | Promise | null (null = not handled)
     Spotlight.configure({scope:'home', slash:false, dictation:'...', suggest:[ids]})
   Pages whose inline scripts run before this file can queue setup with
     (window.__spotlightQ = window.__spotlightQ || []).push(S => {...})                                    */
(function () {
  'use strict';
  if (window.Spotlight && window.Spotlight.__v) return;

  /* ---------- environment ---------- */
  var QS = (function () { try { return new URLSearchParams(location.search); } catch (e) { return new URLSearchParams(''); } })();
  function lsGet(k) { try { return localStorage.getItem(k); } catch (e) { return null; } }
  function lsSet(k, v) { try { localStorage.setItem(k, v); } catch (e) {} }
  var PROJECT = QS.get('project') || lsGet('pyro-studio-current') || 'acme-web';
  var P = encodeURIComponent(PROJECT);
  var PAGE = (location.pathname.split('/').pop() || 'index.html').replace(/\.html?$/, '') || 'index';
  var MAC = /Mac|iPhone|iPad/.test((navigator.platform || '') + ' ' + (navigator.userAgent || ''));
  var KEYTXT = MAC ? 'Cmd K' : 'Ctrl K';
  var RECENT_KEY = 'pyro-studio-spotlight-recent';
  var AGENT_KEY = 'pyro-studio-agent';

  function esc(s) { return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) { return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]; }); }
  function plain(html) { var d = document.createElement('div'); d.innerHTML = String(html == null ? '' : html); return (d.textContent || '').replace(/\s+/g, ' ').trim(); }
  function linked() {
    if (['acme-web', 'acme-dashboard'].indexOf(PROJECT) >= 0) return true;
    try { var d = JSON.parse(lsGet('pyro-studio-backend:' + PROJECT) || 'null'); return !!(d && d.linked); } catch (e) { return false; }
  }
  function agent() { var a = lsGet(AGENT_KEY); return a === 'Codex' ? 'Codex' : 'Claude'; }

  /* ---------- icons (inline SVG only) ---------- */
  function sv(p, w) { return '<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="' + (w || 1.6) + '" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + p + '</svg>'; }
  var IC = {
    search: sv('<circle cx="7" cy="7" r="4.5"/><path d="M10.5 10.5 14 14"/>', 1.8),
    mic: sv('<rect x="5.5" y="1.8" width="5" height="8" rx="2.5"/><path d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2"/>'),
    x: sv('<path d="m4.5 4.5 7 7M11.5 4.5l-7 7"/>', 1.8),
    card: sv('<rect x="2.5" y="3" width="11" height="10" rx="1.6"/><path d="M5 6.5h6M5 9h4"/>'),
    mode: sv('<rect x="2" y="2.5" width="12" height="11" rx="1.6"/><path d="M2 6h12"/>'),
    screen: sv('<rect x="2" y="3" width="12" height="8.5" rx="1.2"/><path d="M6 14h4M8 11.5V14"/>'),
    state: sv('<circle cx="8" cy="8" r="5.5"/><path d="M8 2.5v11"/><path d="M8 2.5a5.5 5.5 0 0 1 0 11z" fill="currentColor" stroke="none"/>'),
    test: sv('<path d="M6 2.5h4M6.5 2.5v4L3 12.5a1 1 0 0 0 .9 1.5h8.2a1 1 0 0 0 .9-1.5L9.5 6.5v-4M4.8 10h6.4"/>'),
    table: sv('<ellipse cx="8" cy="3.8" rx="5" ry="1.8"/><path d="M3 3.8v8.4c0 1 2.2 1.8 5 1.8s5-.8 5-1.8V3.8M3 8c0 1 2.2 1.8 5 1.8s5-.8 5-1.8"/>'),
    map: sv('<circle cx="3.5" cy="8" r="1.6"/><circle cx="12.5" cy="3.5" r="1.6"/><circle cx="12.5" cy="12.5" r="1.6"/><path d="M5 7.3l6-3M5 8.7l6 3"/>'),
    project: sv('<path d="M2 4.5a1 1 0 0 1 1-1h3.2l1.5 1.5H13a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1z"/>'),
    action: sv('<path d="M9 1.8 3.5 9h4L7 14.2 12.5 7h-4z"/>'),
    recent: sv('<circle cx="8" cy="8" r="5.5"/><path d="M8 5v3.2l2 1.3"/>'),
    spark: sv('<path d="M8 2.5 9.3 6.7 13.5 8 9.3 9.3 8 13.5 6.7 9.3 2.5 8 6.7 6.7z"/>'),
    enter: sv('<path d="M13 3.5V8a1.5 1.5 0 0 1-1.5 1.5H3.5M6 7 3.5 9.5 6 12"/>'),
    arrow: sv('<path d="M3 8h10M9 4l4 4-4 4"/>')
  };

  /* ---------- styles ---------- */
  var CSS = [
    '.sl-ov{position:fixed;inset:0;z-index:2147483000;background:rgba(17,20,26,.32);display:flex;justify-content:center;align-items:flex-start;padding:11vh 16px 16px;box-sizing:border-box}',
    '.sl-ov[hidden]{display:none}',
    '.sl-box{width:640px;max-width:100%;max-height:76vh;display:flex;flex-direction:column;background:var(--panel,#fff);color:var(--ink,#16181d);border:1px solid var(--line,#dfe2e7);border-radius:14px;box-shadow:0 24px 60px rgba(15,20,30,.28),0 2px 8px rgba(15,20,30,.12);overflow:hidden;font:13px/1.4 Inter,system-ui,-apple-system,"Segoe UI",sans-serif;text-align:left}',
    '.sl-box *{box-sizing:border-box}',
    '.sl-in{display:flex;align-items:center;gap:8px;padding:10px 12px;border-bottom:1px solid var(--line,#dfe2e7)}',
    '.sl-in>.sl-ic{color:var(--mute,#646a75);display:grid;place-items:center;flex:none}',
    '.sl-in input{flex:1;min-width:120px;border:0;outline:0;background:transparent;color:inherit;font:inherit;font-size:15px;padding:6px 2px}',
    '.sl-in input::placeholder{color:var(--mute,#646a75)}',
    '.sl-mic{flex:none;width:32px;height:32px;border-radius:8px;border:1px solid var(--line,#dfe2e7);background:var(--panel,#fff);color:var(--mute,#646a75);display:grid;place-items:center;cursor:pointer;padding:0}',
    '.sl-mic:hover{color:var(--ink,#16181d);background:var(--panel2,#f5f6f8)}',
    '.sl-mic.on{background:var(--acc,#ff5a1f);border-color:var(--acc,#ff5a1f);color:#fff}',
    '.sl-kbd{flex:none;font-size:11px;color:var(--mute,#646a75);border:1px solid var(--line,#dfe2e7);border-radius:5px;padding:1px 6px;white-space:nowrap}',
    '.sl-chips{display:flex;flex-wrap:wrap;gap:6px;padding:8px 12px 0}',
    '.sl-chips:empty{display:none}',
    '.sl-chip{display:inline-flex;align-items:center;gap:4px;max-width:100%;font-size:11.5px;background:var(--accs,#fff0e9);color:var(--ink,#16181d);border:1px solid color-mix(in srgb,var(--acc,#ff5a1f) 28%,transparent);border-radius:999px;padding:2px 4px 2px 9px}',
    '.sl-chip b{font-weight:600;color:var(--mute,#646a75)}',
    '.sl-chip span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.sl-chip button{border:0;background:transparent;color:var(--mute,#646a75);width:18px;height:18px;border-radius:50%;display:grid;place-items:center;cursor:pointer;padding:0}',
    '.sl-chip button svg{width:11px;height:11px}',
    '.sl-chip button:hover{background:rgba(0,0,0,.08);color:var(--ink,#16181d)}',
    '.sl-res{overflow:auto;padding:6px 6px 8px;min-height:60px}',
    '.sl-g{font-size:11px;font-weight:600;letter-spacing:.02em;color:var(--mute,#646a75);padding:8px 10px 4px}',
    '.sl-row{display:flex;align-items:center;gap:10px;padding:7px 10px;border-radius:8px;cursor:pointer;min-height:34px}',
    '.sl-row .sl-ri{flex:none;color:var(--mute,#646a75);display:grid;place-items:center}',
    '.sl-row .sl-t{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.sl-row .sl-t mark{background:transparent;color:inherit;font-weight:700}',
    '.sl-row .sl-h{flex:none;max-width:42%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--mute,#646a75);font-size:12px}',
    '.sl-row .sl-en{flex:none;color:var(--mute,#646a75);opacity:0;display:grid;place-items:center}',
    '.sl-row.on{background:var(--panel2,#f5f6f8)}',
    '.sl-row.on .sl-en{opacity:1}',
    '.sl-row.on .sl-ri{color:var(--acc,#ff5a1f)}',
    '.sl-row.sl-ask .sl-ri{color:var(--acc,#ff5a1f)}',
    '.sl-prov{flex:none;display:inline-flex;border:1px solid var(--line,#dfe2e7);border-radius:7px;overflow:hidden}',
    '.sl-prov button{border:0;background:transparent;color:var(--mute,#646a75);font:inherit;font-size:11.5px;padding:2px 8px;cursor:pointer}',
    '.sl-prov button.on{background:var(--ink,#16181d);color:var(--panel,#fff)}',
    '.sl-empty{padding:14px 12px;color:var(--mute,#646a75)}',
    '.sl-foot{display:flex;gap:14px;align-items:center;padding:7px 12px;border-top:1px solid var(--line,#dfe2e7);color:var(--mute,#646a75);font-size:11.5px;background:var(--panel2,#f5f6f8)}',
    '.sl-foot .sl-sp{flex:1}',
    '.sl-conv{display:grid;gap:10px;padding:10px 8px 4px}',
    '.sl-q{justify-self:end;max-width:85%;background:var(--panel2,#f5f6f8);border:1px solid var(--line,#dfe2e7);border-radius:12px 12px 4px 12px;padding:8px 11px;white-space:pre-wrap;word-break:break-word}',
    '.sl-a{justify-self:start;max-width:92%;display:flex;gap:9px;align-items:flex-start}',
    '.sl-av{flex:none;width:24px;height:24px;border-radius:50%;background:var(--accs,#fff0e9);color:var(--acc,#ff5a1f);display:grid;place-items:center}',
    '.sl-av svg{width:14px;height:14px}',
    '.sl-bub{background:var(--panel,#fff);border:1px solid var(--line,#dfe2e7);border-radius:12px 12px 12px 4px;padding:8px 11px;white-space:pre-wrap;word-break:break-word}',
    '.sl-who{font-size:11px;color:var(--mute,#646a75);margin-bottom:2px}',
    '.sl-dots{display:inline-flex;gap:4px;padding:4px 0}',
    '.sl-dots i{width:6px;height:6px;border-radius:50%;background:var(--mute,#646a75);opacity:.35;animation:slDot 1s infinite}',
    '.sl-dots i:nth-child(2){animation-delay:.15s}.sl-dots i:nth-child(3){animation-delay:.3s}',
    '@keyframes slDot{0%,80%,100%{opacity:.25}40%{opacity:1}}',
    '.sl-btns{display:flex;gap:8px;justify-content:flex-end;padding:10px 8px 4px;flex-wrap:wrap}',
    '.sl-btn{font:inherit;font-size:12.5px;font-weight:500;border:1px solid var(--line,#dfe2e7);background:var(--panel,#fff);color:var(--ink,#16181d);border-radius:8px;padding:6px 12px;cursor:pointer;display:inline-flex;align-items:center;gap:6px}',
    '.sl-btn:hover{background:var(--panel2,#f5f6f8)}',
    '.sl-btn.p{background:var(--acc,#ff5a1f);border-color:var(--acc,#ff5a1f);color:#fff}',
    '.sl-btn.p:hover{filter:brightness(.95)}',
    '.sl-btn:focus-visible,.sl-mic:focus-visible,.sl-chip button:focus-visible{outline:2px solid var(--acc,#ff5a1f);outline-offset:1px}',
    '.sl-listen{color:var(--acc,#ff5a1f);font-size:12px;flex:none}',
    '@media (max-width:560px){.sl-ov{padding-top:56px}.sl-row .sl-h{display:none}.sl-kbd{display:none}}'
  ].join('\n');

  /* ---------- built-in data ---------- */
  var SCREENS = [
    ['Pricing', '/pricing'], ['Checkout', '/checkout'], ['Settings · Team', '/settings/team'], ['Settings · Members', '/settings/members'],
    ['Onboarding', '/onboarding'], ['Usage', '/usage'], ['Sign in', '/signin'], ['Dashboard', '/']
  ];
  var STATES = [['default', 'Default'], ['pro', 'Signed in · Pro user'], ['loading', 'Slow network'], ['empty', 'No plans'], ['error', 'Server error']];
  var PLANS = [
    ['p1', 'Upgrade to Pro from pricing', 'Checkout'], ['p2', 'Downgrade to Starter', 'Checkout'], ['p3', 'Annual switch keeps credit', 'Checkout'],
    ['p4', 'Coupon at checkout', 'Checkout'], ['p5', 'Sign in with email', 'Auth'], ['p6', 'Magic link expired', 'Auth'], ['p7', 'SSO for Team plan', 'Auth'],
    ['p8', 'First project in under a minute', 'Onboarding'], ['p9', 'Invite a teammate', 'Onboarding'], ['p10', 'Yearly toggle updates prices', 'Pricing']
  ];
  var TABLES = ['users', 'teams', 'team_members', 'plans', 'subscriptions', 'invoices'];
  var DIAGRAMS = [['sitemap', 'Sitemap'], ['flow', 'User flow'], ['data', 'Data model']];

  function cardsData() {
    var D = window.STUDIO_DATA;
    if (!D || !D.cards) return [];
    var cols = {}; (D.columns || []).forEach(function (c) { cols[c.id] = c.title; });
    return D.cards.map(function (c) {
      return { id: 'card:' + c.ticketKey, kind: 'card', title: c.ticketKey + ' ' + c.title, hint: cols[c.columnId] || '', kw: c.workflowType + ' ' + (c.descriptionPlain || ''), href: 'build.html?project=' + P + '&card=' + encodeURIComponent(c.ticketKey) };
    });
  }
  function projectsData() {
    var l = [];
    try { var d = JSON.parse(lsGet('pyro-studio-home-v1') || 'null'); l = ((d && d.projects) || []).filter(function (p) { return p && typeof p.n === 'string' && p.n; }); } catch (e) {}
    if (!l.length) l = [{ n: 'acme-web' }, { n: 'acme-dashboard' }, { n: 'design-system' }];
    return l.map(function (p) {
      var fw = (p.fw || []).join(' · ');
      return { id: 'project:' + p.n, kind: 'project', title: p.n, hint: p.n === PROJECT ? 'Current project' : (fw || 'Project'), kw: 'project ' + fw, href: 'overview.html?project=' + encodeURIComponent(p.n) };
    });
  }
  function builtinItems() {
    var out = [];
    if (CFG.scope === 'home') return projectsData();
    var modes = [['overview', 'Overview', 'Cards, agents and what waits for you'], ['build', 'Build', 'Card chats, plans and agents'], ['studio', 'Design', 'Canvas, states and tokens'], ['e2e', 'Test', 'E2E plans and runs']];
    if (linked()) modes.push(['backend', 'Backend', 'Database, APIs, environments']);
    modes.forEach(function (m) { out.push({ id: 'mode:' + m[0], kind: 'mode', title: m[1], hint: m[0] === PAGE ? 'You are here' : 'Mode · ' + m[2], kw: 'mode go to switch ' + m[2], href: m[0] + '.html?project=' + P }); });
    out = out.concat(cardsData());
    SCREENS.forEach(function (s) { out.push({ id: 'screen:' + s[1], kind: 'screen', title: s[0], hint: 'Screen · ' + s[1], kw: 'screen route page ' + s[1], href: 'studio.html?project=' + P }); });
    STATES.forEach(function (s) { out.push({ id: 'state:' + s[0], kind: 'state', title: s[1], hint: 'State', kw: 'state ' + s[0], href: 'studio.html?project=' + P }); });
    PLANS.forEach(function (p) { out.push({ id: 'plan:' + p[0], kind: 'test', title: p[1], hint: 'Test plan · ' + p[2], kw: 'test plan e2e ' + p[2], href: 'e2e.html?project=' + P }); });
    if (linked()) TABLES.forEach(function (t) { out.push({ id: 'table:' + t, kind: 'table', title: t, hint: 'Backend table', kw: 'table database db', href: 'backend.html?project=' + P }); });
    DIAGRAMS.forEach(function (d) { out.push({ id: 'map:' + d[0], kind: 'map', title: d[1], hint: 'Map diagram', kw: 'map diagram', href: 'build.html?project=' + P + '&map=1&diag=' + d[0] }); });
    out = out.concat(projectsData());
    return out;
  }
  function globalActions() {
    if (CFG.scope === 'home') return [];
    var a = [];
    if (PAGE !== 'overview') a.push({ id: 'g:overview', title: 'Go to Overview', hint: 'Mode', run: function () { location.href = 'overview.html?project=' + P; } });
    var sb = document.getElementById('shareBtn');
    if (sb) a.push({ id: 'g:share', title: 'Share', hint: 'Link for teammates', run: function () { sb.click(); } });
    a.push({ id: 'g:agent', title: 'Ask with ' + (agent() === 'Claude' ? 'Codex' : 'Claude') + ' instead', hint: 'Agent for Ask', kw: 'switch agent provider codex claude', run: function () { lsSet(AGENT_KEY, agent() === 'Claude' ? 'Codex' : 'Claude'); return ''; } });
    a.push({ id: 'g:copy', title: 'Copy link to this page', hint: 'Clipboard', run: function () { try { navigator.clipboard.writeText(location.href); } catch (e) {} } });
    a.push({ id: 'g:home', title: 'All projects', hint: 'Projects home', kw: 'home projects', run: function () { location.href = 'home.html'; } });
    return a;
  }

  /* ---------- registry ---------- */
  var CFG = { scope: 'project', slash: true, dictation: '', suggest: null };
  var actionFns = [], itemFns = [], ctxFn = null, askFn = null;
  function call(fn) { try { var r = fn(); return Array.isArray(r) ? r.filter(Boolean) : []; } catch (e) { console.warn('spotlight provider', e); return []; } }
  function pageActions() { var out = []; actionFns.forEach(function (f) { out = out.concat(call(f)); }); return out; }
  function allItems() {
    var map = new Map();
    builtinItems().forEach(function (it) { map.set(it.id, it); });
    itemFns.forEach(function (f) { call(f).forEach(function (it) { var base = map.get(it.id) || {}; map.set(it.id, Object.assign({}, base, it)); }); });
    return Array.from(map.values());
  }
  function contextChips() {
    if (!ctxFn) return [];
    var l = call(ctxFn).filter(function (c) { return c && c.value != null && c.value !== ''; });
    return l.filter(function (c) { return !removed[c.label + ':' + c.value]; });
  }

  /* ---------- recent ---------- */
  function recentList() { try { var l = JSON.parse(lsGet(RECENT_KEY) || '[]'); return Array.isArray(l) ? l : []; } catch (e) { return []; } }
  function pushRecent(it) {
    if (!it || !it.id || it.kind === 'ask') return;
    var e = { id: it.id, title: it.title, hint: it.hint || '', kind: it.kind || 'action', href: it.href || null, page: PAGE, project: PROJECT };
    var l = recentList().filter(function (x) { return x.id !== e.id; });
    l.unshift(e); lsSet(RECENT_KEY, JSON.stringify(l.slice(0, 12)));
  }

  /* ---------- matching ---------- */
  function score(it, q) {
    var t = String(it.title || '').toLowerCase(), hay = (t + ' ' + (it.hint || '') + ' ' + (it.kw || '')).toLowerCase();
    var toks = q.split(/\s+/).filter(Boolean);
    var all = toks.every(function (k) { return hay.indexOf(k) >= 0; });
    if (all) {
      var i = t.indexOf(toks[0]);
      if (i === 0) return 100;
      if (i > 0) return 80 - Math.min(i, 30) + (/\s/.test(t[i - 1]) ? 8 : 0);
      return 40;
    }
    /* subsequence on the title for short typos like "acm151" */
    var s = q.replace(/\s+/g, ''), j = 0;
    for (var n = 0; n < t.length && j < s.length; n++) if (t[n] === s[j]) j++;
    return j === s.length && s.length > 1 ? 10 : -1;
  }
  function hl(title, q) {
    var t = String(title), k = (q.split(/\s+/).filter(Boolean)[0] || '').toLowerCase();
    if (!k) return esc(t);
    var i = t.toLowerCase().indexOf(k);
    if (i < 0) return esc(t);
    return esc(t.slice(0, i)) + '<mark>' + esc(t.slice(i, i + k.length)) + '</mark>' + esc(t.slice(i + k.length));
  }

  /* ---------- DOM ---------- */
  var ov, box, inp, chipsEl, res, foot, micBtn, listenEl;
  var st = { open: false, q: '', active: 0, rows: [], mode: 'list', conv: null, prevFocus: null, micT: null, micOn: false };
  var removed = {};

  function build() {
    if (ov) return;
    var style = document.createElement('style'); style.id = 'sl-style'; style.textContent = CSS; document.head.appendChild(style);
    ov = document.createElement('div'); ov.className = 'sl-ov'; ov.hidden = true;
    ov.innerHTML = '<div class="sl-box" role="dialog" aria-modal="true" aria-label="Search and ask">' +
      '<div class="sl-in"><span class="sl-ic">' + IC.search + '</span>' +
      '<input id="slInput" type="text" autocomplete="off" spellcheck="false" aria-label="Search or ask" aria-controls="slRes" placeholder="Search cards, screens, tests, actions, or ask anything">' +
      '<span class="sl-listen" id="slListen" hidden>Listening...</span>' +
      '<button class="sl-mic" id="slMic" type="button" title="Hold to talk" aria-label="Hold to talk">' + IC.mic + '</button>' +
      '<span class="sl-kbd">' + KEYTXT + '</span></div>' +
      '<div class="sl-chips" id="slChips"></div>' +
      '<div class="sl-res" id="slRes" role="listbox"></div>' +
      '<div class="sl-foot" id="slFoot"></div></div>';
    document.body.appendChild(ov);
    box = ov.firstChild; inp = ov.querySelector('#slInput'); chipsEl = ov.querySelector('#slChips'); res = ov.querySelector('#slRes'); foot = ov.querySelector('#slFoot'); micBtn = ov.querySelector('#slMic'); listenEl = ov.querySelector('#slListen');

    ov.addEventListener('mousedown', function (e) { if (e.target === ov) { e.preventDefault(); close(); } });
    inp.addEventListener('input', function () { st.q = inp.value; st.active = 0; st.auto = true; if (st.mode !== 'list') st.mode = 'list'; render(); });
    res.addEventListener('mousemove', function (e) { var r = e.target.closest && e.target.closest('.sl-row'); if (!r) return; var i = +r.dataset.i; if (i !== st.active) { st.active = i; paintActive(); } });
    res.addEventListener('click', function (e) {
      var pv = e.target.closest && e.target.closest('[data-prov]');
      if (pv) { e.stopPropagation(); lsSet(AGENT_KEY, pv.dataset.prov); render(); inp.focus(); return; }
      var b = e.target.closest && e.target.closest('[data-btn]');
      if (b) { convButton(b.dataset.btn); return; }
      var r = e.target.closest && e.target.closest('.sl-row');
      if (r) runRow(st.rows[+r.dataset.i]);
    });
    chipsEl.addEventListener('click', function (e) { var b = e.target.closest && e.target.closest('[data-rm]'); if (!b) return; removed[b.dataset.rm] = 1; renderChips(); inp.focus(); });
    /* mic: hold to talk; a click also works for keyboard users */
    var micStart = function (e) { if (e) e.preventDefault(); if (st.micOn) return; st.micOn = true; micBtn.classList.add('on'); listenEl.hidden = false; clearTimeout(st.micT); st.micT = setTimeout(micFill, 1000); };
    micBtn.addEventListener('pointerdown', micStart);
    micBtn.addEventListener('mousedown', function (e) { if (!window.PointerEvent) micStart(e); else e.preventDefault(); });
    micBtn.addEventListener('click', function () { if (!st.micOn && !inp.value) micStart(); });
    micBtn.addEventListener('keydown', function (e) { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); e.stopPropagation(); micStart(); } });
  }
  function micFill() {
    st.micOn = false; if (!micBtn) return; micBtn.classList.remove('on'); listenEl.hidden = true;
    var s = CFG.dictation || 'What is waiting for me today?';
    inp.value = s; st.q = s; st.mode = 'list'; render();
    st.active = Math.max(0, st.rows.findIndex(function (r) { return r.kind === 'ask'; })); paintActive(); inp.focus();
  }

  function renderChips() {
    var l = contextChips();
    chipsEl.innerHTML = l.map(function (c) {
      var k = c.label + ':' + c.value;
      return '<span class="sl-chip" title="' + esc(c.label + ': ' + c.value) + '"><span><b>' + esc(c.label) + ':</b> ' + esc(c.value) + '</span><button type="button" data-rm="' + esc(k) + '" aria-label="Remove ' + esc(c.label) + ' context">' + IC.x + '</button></span>';
    }).join('');
  }

  function iconFor(it) { return IC[it.kind] || (it.kind === 'ask' ? IC.spark : it.recent ? IC.recent : IC.action); }

  function compute() {
    var q = st.q.trim().toLowerCase(), groups = [];
    var acts = pageActions(), glob = globalActions();
    if (!q) {
      var rec = [];
      var items = allItems(), byId = {};
      items.forEach(function (it) { byId[it.id] = it; });
      acts.concat(glob).forEach(function (a) { byId[a.id] = Object.assign({ kind: 'action' }, a); });
      recentList().forEach(function (r) {
        if (rec.length >= 5) return;
        if (CFG.scope === 'home' && r.kind !== 'project') return;
        var live = byId[r.id];
        if (live && (r.project === PROJECT || r.kind === 'project')) rec.push(Object.assign({}, live, { recent: true }));
        else if (r.href && r.kind !== 'action') rec.push({ id: r.id, kind: r.kind, title: r.title, hint: r.hint, href: r.href, recent: true });
      });
      if (rec.length) groups.push(['Recent', rec]);
      if (CFG.scope === 'home') groups.push(['Projects', items.slice(0, 8)]);
      else {
        var sug = acts.slice(0, 6);
        if (CFG.suggest) sug = CFG.suggest.map(function (id) { return byId[id]; }).filter(Boolean).concat(sug.filter(function (a) { return CFG.suggest.indexOf(a.id) < 0; })).slice(0, 6);
        if (sug.length) groups.push(['Suggested', sug.map(function (a) { return Object.assign({ kind: 'action' }, a); })]);
      }
      return groups;
    }
    var gi = allItems().map(function (it) { return [score(it, q), it]; }).filter(function (x) { return x[0] >= 0; })
      .sort(function (a, b) { return b[0] - a[0]; }).slice(0, 8).map(function (x) { return Object.assign({}, x[1], { _s: x[0] }); });
    if (gi.length) groups.push([CFG.scope === 'home' ? 'Projects' : 'Go to', gi]);
    var seen = {};
    var ga = acts.concat(glob).filter(function (a) { if (seen[a.id]) return false; seen[a.id] = 1; return true; })
      .map(function (a, i) { var s = score(a, q); return [s < 0 ? -1 : s + (i < acts.length ? 5 : 0), a]; }).filter(function (x) { return x[0] >= 0; })
      .sort(function (a, b) { return b[0] - a[0]; }).slice(0, 8).map(function (x) { return Object.assign({ kind: 'action' }, x[1], { _s: x[0] }); });
    if (ga.length) groups.push(['Actions', ga]);
    groups.push(['Ask', [{ id: 'ask', kind: 'ask', title: 'Ask ' + agent() + ': ' + st.q.trim() }]]);
    return groups;
  }

  function render() {
    if (!ov) return;
    renderChips();
    if (st.mode !== 'list') { renderConv(); return; }
    var groups = compute(), rows = [], h = '';
    var q = st.q.trim();
    groups.forEach(function (g) {
      h += '<div class="sl-g">' + esc(g[0]) + '</div>';
      g[1].forEach(function (it) {
        var i = rows.length; rows.push(it);
        if (it.kind === 'ask') {
          var a = agent();
          h += '<div class="sl-row sl-ask" role="option" data-i="' + i + '"><span class="sl-ri">' + IC.spark + '</span><span class="sl-t">Ask ' + esc(a) + ': <b>' + esc(q) + '</b></span>' +
            '<span class="sl-prov" role="group" aria-label="Agent"><button type="button" data-prov="Claude" class="' + (a === 'Claude' ? 'on' : '') + '">Claude</button><button type="button" data-prov="Codex" class="' + (a === 'Codex' ? 'on' : '') + '">Codex</button></span>' +
            '<span class="sl-en">' + IC.enter + '</span></div>';
        } else {
          h += '<div class="sl-row" role="option" data-i="' + i + '"><span class="sl-ri">' + (it.recent ? IC.recent : iconFor(it)) + '</span><span class="sl-t">' + hl(it.title, q) + '</span>' + (it.hint ? '<span class="sl-h">' + esc(it.hint) + '</span>' : '') + '<span class="sl-en">' + IC.enter + '</span></div>';
        }
      });
    });
    if (!q) h += '<div class="sl-empty">Type to search, or ask anything</div>';
    st.rows = rows;
    if (st.auto) { st.auto = false; var best = -1; rows.forEach(function (r, i) { if (r._s != null && r._s > best) { best = r._s; st.active = i; } });
      /* a sentence that only loosely matches something is probably a question */
      if (q.split(/\s+/).length >= 4 && best < 80) st.active = rows.length - 1; }
    if (st.active >= rows.length) st.active = rows.length - 1;
    if (st.active < 0) st.active = 0;
    res.innerHTML = h;
    foot.innerHTML = '<span>Up and Down to move</span><span>Enter to open</span><span>Esc to close</span><span class="sl-sp"></span><span>' + (CFG.scope === 'home' ? 'Projects and Ask' : esc(PROJECT)) + '</span>';
    paintActive();
  }
  function paintActive() {
    var els = res.querySelectorAll('.sl-row');
    els.forEach(function (el) { var on = +el.dataset.i === st.active; el.classList.toggle('on', on); el.setAttribute('aria-selected', on ? 'true' : 'false'); });
    var a = res.querySelector('.sl-row.on');
    if (a && a.scrollIntoView) { var r = a.getBoundingClientRect(), b = res.getBoundingClientRect(); if (r.top < b.top || r.bottom > b.bottom) a.scrollIntoView({ block: 'nearest' }); }
  }

  /* ---------- running rows ---------- */
  function runRow(it) {
    if (!it) return;
    if (it.kind === 'ask') { ask(st.q.trim()); return; }
    pushRecent(it);
    if (typeof it.run === 'function') {
      close();
      var r;
      try { r = it.run(); } catch (e) { console.error(e); }
      if (typeof r === 'string') open(r);
      return;
    }
    if (it.href) { close(); location.href = it.href; }
  }

  /* ---------- ask ---------- */
  function ctxObj() {
    var chips = contextChips(), get = function (l) { var c = chips.find(function (x) { return x.label.toLowerCase() === l.toLowerCase(); }); return c ? c.value : null; };
    return { project: PROJECT, page: PAGE, agent: agent(), chips: chips, card: get('Card'), get: get };
  }
  function fallback() { return { answer: "I'd do this in a Build chat with full context." }; }
  function ask(text) {
    if (!text) return;
    var ctx = ctxObj(), tok = {};
    st.mode = 'thinking'; st.conv = { q: text, a: null, res: null, ctx: ctx, tok: tok };
    render();
    var started = Date.now();
    var p;
    try { p = askFn ? askFn(text, ctx) : null; } catch (e) { console.error(e); p = null; }
    Promise.resolve(p).catch(function (e) { console.error(e); return null; }).then(function (r) {
      if (!r || !r.answer) r = Object.assign(fallback(), r && r.action ? { action: r.action, actionLabel: r.actionLabel } : {});
      var wait = Math.max(0, 700 - (Date.now() - started));
      setTimeout(function () {
        if (!st.conv || st.conv.tok !== tok) return;
        st.conv.res = r; st.mode = 'answer'; render();
        var b = res.querySelector('[data-btn="' + (r.action ? 'action' : r.done ? 'done' : 'continue') + '"]');
        if (b) b.focus();
      }, wait);
    });
  }
  function continueUrl(c) {
    var card = (c && c.ctx && c.ctx.card) || 'ACME-151';
    var p = (c && c.ctx && c.ctx.project) || PROJECT;
    return 'build.html?project=' + encodeURIComponent(p) + '&card=' + encodeURIComponent(card) + '&ask=' + encodeURIComponent(c ? c.q : '');
  }
  function renderConv() {
    var c = st.conv; if (!c) return;
    var r = c.res;
    var h = '<div class="sl-conv"><div class="sl-q">' + esc(c.q) + '</div><div class="sl-a"><span class="sl-av">' + IC.spark + '</span><div class="sl-bub"><div class="sl-who">' + esc(c.ctx.agent) + '</div>' +
      (r ? esc(plain(r.answer)) : '<span class="sl-dots" aria-label="Thinking"><i></i><i></i><i></i></span>') + '</div></div></div>';
    if (r) {
      h += '<div class="sl-btns">' +
        (r.action ? '<button type="button" class="sl-btn p" data-btn="action">' + esc(r.actionLabel || 'Open') + '</button>' : '') +
        '<button type="button" class="sl-btn' + (!r.action && !r.done ? ' p' : '') + '" data-btn="continue">Continue in Build ' + IC.arrow + '</button>' +
        '<button type="button" class="sl-btn' + (!r.action && r.done ? ' p' : '') + '" data-btn="done">Done</button></div>';
    }
    res.innerHTML = h; st.rows = [];
    foot.innerHTML = '<span>' + (r ? 'Enter to confirm' : 'Working...') + '</span><span>Esc to close</span><span>Type to search again</span><span class="sl-sp"></span><span>' + esc(PROJECT) + '</span>';
  }
  function convButton(k) {
    var c = st.conv; if (!c || !c.res) return;
    if (k === 'done') { close(); return; }
    if (k === 'continue') { close(); location.href = continueUrl(c); return; }
    if (k === 'action') { var f = c.res.action; close(); try { f && f(); } catch (e) { console.error(e); } }
  }

  /* ---------- open / close ---------- */
  function open(prefill) {
    build();
    if (!st.open) { st.prevFocus = document.activeElement; removed = {}; }
    st.open = true; ov.hidden = false;
    st.mode = 'list'; st.conv = null; st.active = 0;
    var v = typeof prefill === 'string' ? prefill : '';
    inp.value = v; st.q = v;
    render();
    inp.focus();
    try { inp.setSelectionRange(v.length, v.length); } catch (e) {}
    /* a prefilled question starts on the Ask row */
    if (v) { st.active = Math.max(0, st.rows.findIndex(function (r) { return r.kind === 'ask'; })); paintActive(); }
  }
  function close() {
    if (!ov || !st.open) return;
    st.open = false; ov.hidden = true; st.mode = 'list'; st.conv = null;
    clearTimeout(st.micT); st.micOn = false; if (micBtn) micBtn.classList.remove('on'); if (listenEl) listenEl.hidden = true;
    var pf = st.prevFocus; st.prevFocus = null;
    if (document.activeElement && ov.contains(document.activeElement)) { try { document.activeElement.blur(); } catch (e) {} }
    try { if (pf && pf.focus && document.contains(pf) && pf !== document.body && pf.offsetParent !== null) pf.focus({ preventScroll: true }); } catch (e) {}
  }

  /* ---------- keys ---------- */
  function typing(t) { return t && (/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable); }
  window.addEventListener('keydown', function (e) {
    var k = e.key;
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && (k === 'k' || k === 'K')) {
      e.preventDefault(); e.stopImmediatePropagation();
      if (st.open) close(); else open();
      return;
    }
    if (!st.open) {
      if (k === '/' && CFG.slash && !e.metaKey && !e.ctrlKey && !e.altKey && !typing(e.target)) { e.preventDefault(); e.stopImmediatePropagation(); open(); }
      return;
    }
    /* the spotlight owns the keyboard while it is open */
    e.stopImmediatePropagation();
    if (k === 'Escape') { e.preventDefault(); close(); return; }
    if (st.mode === 'list') {
      if (k === 'ArrowDown' || k === 'ArrowUp') {
        e.preventDefault(); if (!st.rows.length) return;
        st.active = (st.active + (k === 'ArrowDown' ? 1 : -1) + st.rows.length) % st.rows.length; paintActive(); return;
      }
      if (k === 'Enter' && e.target === inp && !e.isComposing) { e.preventDefault(); runRow(st.rows[st.active]); return; }
      if (k === 'Backspace' && e.target === inp && !inp.value) { var l = contextChips(); if (l.length) { var c = l[l.length - 1]; removed[c.label + ':' + c.value] = 1; renderChips(); } return; }
    } else if (st.mode === 'answer') {
      if (k === 'Enter' && e.target === inp && !e.isComposing) { e.preventDefault(); var r = st.conv && st.conv.res; convButton(r && r.action ? 'action' : r && r.done ? 'done' : 'continue'); return; }
    } else if (st.mode === 'thinking' && k === 'Enter') { e.preventDefault(); }
  }, true);
  window.addEventListener('keyup', function (e) {
    if (!st.open) return;
    e.stopImmediatePropagation();
  }, true);
  window.addEventListener('pointerup', function () { if (st.micOn && st.micT) { /* keep the fake dictation running to its end */ } }, true);

  /* every page's Ask AI button opens the spotlight */
  document.addEventListener('click', function (e) {
    var b = e.target && e.target.closest && e.target.closest('#askBtn,[data-spotlight]');
    if (!b) return;
    e.preventDefault(); e.stopImmediatePropagation();
    open(b.getAttribute('data-spotlight-prefill') || '');
  }, true);

  /* ---------- API ---------- */
  var API = {
    __v: 1,
    open: function (prefill) { open(prefill); },
    close: close,
    isOpen: function () { return st.open; },
    ask: function (text) { open(text); ask(text); },
    registerActions: function (fn) { if (typeof fn === 'function') actionFns.push(fn); },
    registerItems: function (fn) { if (typeof fn === 'function') itemFns.push(fn); },
    setContext: function (fn) { ctxFn = typeof fn === 'function' ? fn : null; },
    onAsk: function (fn) { askFn = typeof fn === 'function' ? fn : null; },
    configure: function (o) { Object.assign(CFG, o || {}); },
    shortcut: KEYTXT,
    project: PROJECT
  };
  window.Spotlight = API;

  /* label the page's Ask AI button with the shortcut */
  function tagButton() { var b = document.getElementById('askBtn'); if (b) { b.title = 'Search and ask (' + KEYTXT + ')'; b.setAttribute('aria-keyshortcuts', MAC ? 'Meta+K' : 'Control+K'); } }

  /* shared card data for pages that do not load it */
  function ensureData() {
    if (window.STUDIO_DATA || CFG.scope === 'home') return;
    var s = document.createElement('script'); s.src = 'studio-data.js';
    s.onload = function () { if (st.open && st.mode === 'list') render(); };
    document.head.appendChild(s);
  }

  var q = window.__spotlightQ || [];
  window.__spotlightQ = { push: function (f) { try { f(API); } catch (e) { console.error(e); } } };
  q.forEach(function (f) { try { f(API); } catch (e) { console.error(e); } });
  function boot() { tagButton(); ensureData(); }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
})();
