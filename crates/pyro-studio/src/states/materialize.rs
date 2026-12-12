//! States as fork profiles.
//!
//! The workspace's app, loaded once, is the **root profile**. Each State is a profile whose
//! `base` is its base State's profile (or the root) and whose `setup` applies the State's own
//! differences on top of that snapshot. A frame of a State is then a `fork()` of its profile:
//! the app already booted, the mocks registered, the form filled.
//!
//! How each part is applied (`compile`):
//!
//! | Part | In the profile |
//! | --- | --- |
//! | `network` | `Pyro.run` `mock` / `unmock` steps (they live in the profile's browser context, so frames inherit them) |
//! | `storage`, cookie auth | one `eval` step on the loaded document: `document.cookie`, `localStorage`, `sessionStorage` |
//! | `auth` login | a `goto` to the login route, the login steps, then the State's route |
//! | `environment` color scheme, reduced motion | a `media` step; viewport: a `viewport` step and the profile's viewport |
//! | `environment` locale, time zone, clock, geolocation, permissions | the profile's `initScripts` (page-script emulation). Pyro installs them only on a page it boots itself, so such a State is a profile of its own (no `base`) that replays its whole effective State |
//! | `route` | a `goto` (a full load, so the app boots under the mocks and storage above) |
//! | `ui.forms` | an `eval` step per control: native value setter plus `input`/`change` events |
//! | `steps` | `act` / `keyboard` / `check` / `eval` steps |
//! | `ui.dialogs`, `ui.pseudo`, `ui.scroll` | `eval` steps, last, so earlier steps cannot undo them |
//!
//! A State that changes anything the app reads while it boots (route, network, storage, auth,
//! environment) reloads the page, and then replays its *effective* `ui` and `steps` (the
//! reload dropped the base's); one that only changes `ui` or `steps` applies just its own on
//! top of the base's page.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::model::{Auth, DialogOpen, Environment, FormValue, Mock, State, Step, Target, Ui};
use super::server::ForkServer;
use super::store::Store;

/// Bumped when `compile` changes what a State becomes, so cached profiles are void.
const COMPILER: u32 = 1;

/// How far a State is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum Phase {
    /// Being built (its profile boots in the template).
    Building,
    /// Frames can be opened.
    Ready,
    /// See `message` and `step`.
    Failed,
}

/// Where a State is, for the sidebar and the State panel.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct StateStatus {
    pub id: String,
    pub phase: Phase,
    /// What failed, as a sentence: "mock GET /api/items: ...", "step 2 (click ...): timed out".
    pub message: String,
    /// The State part that failed (`network`, `storage`, `environment`, `route`, `ui`, `steps`, `auth`, `base`, `app`), empty otherwise.
    pub part: String,
    /// Milliseconds from registering the profile to its being ready (0 when taken from the cache).
    pub build_ms: f64,
    /// Whether this build was skipped because nothing it depends on changed.
    pub cached: bool,
    /// The profile's content hash (hex).
    pub hash: String,
}

pub type OnStatus<'a> = &'a (dyn Fn(&StateStatus) + Sync);

struct Built {
    /// What the build depends on, the app generation included: equal means the profile can be kept.
    hash: u64,
    /// What the State is, without the generation: the hash the status shows (an app change alone
    /// does not make a State, or what was rendered from it, a different State).
    content: u64,
    profile: u64,
    status: StateStatus,
}

#[derive(Default)]
struct Cache {
    epoch: u64,
    root: Option<(u64, u64)>,
    states: HashMap<String, Built>,
    /// Profiles replaced by a rebuild, retired when the batch is done (those the server would
    /// not retire yet, because another profile is still built on them, stay for the next batch).
    retired: Vec<u64>,
}

/// Keeps what is built, keyed by content hash.
#[derive(Default)]
pub struct Materializer {
    cache: std::sync::Mutex<Cache>,
    /// What frames and the panel read while a build runs: each State's latest status and profile.
    view: std::sync::Mutex<HashMap<String, (u64, StateStatus)>>,
    /// The server epoch the last batch built for (0: nothing built yet).
    built_epoch: std::sync::atomic::AtomicU64,
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(0x0100_0000_01b3);
}

fn hash_of(parts: &[&[u8]]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in parts {
        fnv(&mut h, p);
    }
    h
}

// ───────────────────────────── compile ─────────────────────────────

/// A State's profile, before it is registered.
#[derive(Debug)]
pub struct Plan {
    pub viewport: (u32, u32),
    pub init_scripts: Vec<String>,
    pub setup: Vec<Value>,
    /// One per setup step: which part of the State it came from and a phrase for it.
    pub labels: Vec<(&'static str, String)>,
    /// Bytes the setup was made from that are not in the State itself (mock files).
    pub files: Vec<u8>,
}

/// The absolute URL of `route` on the app at `app_url`.
pub fn absolute(app_url: &str, route: Option<&str>) -> String {
    match route {
        None | Some("") => app_url.to_owned(),
        Some(r) if r.contains("://") => r.to_owned(),
        Some(r) => {
            let origin = match app_url.find("://") {
                Some(i) => match app_url[i + 3..].find('/') {
                    Some(j) => &app_url[..i + 3 + j],
                    None => app_url,
                },
                None => app_url.trim_end_matches('/'),
            };
            if r.starts_with('/') { format!("{origin}{r}") } else { format!("{origin}/{r}") }
        }
    }
}

fn locator(t: &Target) -> Value {
    let mut l = serde_json::Map::new();
    if let Some(r) = &t.role {
        l.insert("role".into(), json!(r));
        if let Some(n) = &t.name {
            l.insert("name".into(), json!(n));
        }
    } else if let Some(x) = &t.text {
        l.insert("text".into(), json!(x));
    } else if let Some(x) = &t.label {
        l.insert("label".into(), json!(x));
    } else if let Some(x) = &t.css {
        l.insert("css".into(), json!(x));
    } else if let Some(x) = &t.test_id {
        l.insert("testId".into(), json!(x));
    }
    Value::Object(l)
}

fn step_json(step: &Step, app_url: &str) -> Value {
    let act = |t: &Target, action: &str, value: Option<&str>| {
        let mut a = json!({ "locator": locator(t), "action": action });
        if let Some(v) = value {
            a["value"] = json!(v);
        }
        json!({ "act": a })
    };
    match step {
        Step::Click { target } => act(target, "click", None),
        Step::Hover { target } => act(target, "hover", None),
        Step::Fill { target, value } => act(target, "fill", Some(value)),
        Step::Check { target } => act(target, "check", None),
        Step::Uncheck { target } => act(target, "uncheck", None),
        Step::Press { key, target: Some(t) } => act(t, "press", Some(key)),
        Step::Press { key, target: None } => json!({ "keyboard": { "press": key } }),
        Step::Type { text } => json!({ "keyboard": { "type": text } }),
        Step::Wait { target: Some(t), .. } => json!({ "check": { "locator": locator(t), "assert": "visible", "timeout": 10000 } }),
        Step::Wait { ms: Some(ms), .. } => {
            json!({ "eval": { "expression": format!("new Promise((r) => setTimeout(r, {ms}))"), "timeout": u64::from(*ms) + 5000 } })
        }
        Step::Wait { .. } => json!({ "idle": { "timeout": 3000 } }),
        Step::Goto { route } => json!({ "goto": { "url": absolute(app_url, Some(route)) } }),
    }
}

fn pattern(m: &super::model::MockMatch) -> Value {
    if m.regex { json!({ "regex": m.url }) } else { json!(m.url) }
}

fn mock_json(m: &Mock, worktree: &std::path::Path, files: &mut Vec<u8>) -> Result<Value, String> {
    let mut o = serde_json::Map::new();
    o.insert("url".into(), pattern(&m.matcher));
    if let Some(method) = &m.matcher.method {
        o.insert("method".into(), json!(method));
    }
    if let Some(r) = &m.respond {
        if let Some(s) = r.status {
            o.insert("status".into(), json!(s));
        }
        if !r.headers.is_empty() {
            o.insert("headers".into(), json!(r.headers));
        }
        if let Some(c) = &r.content_type {
            o.insert("contentType".into(), json!(c));
        }
        if let Some(j) = &r.json {
            o.insert("json".into(), j.clone());
        } else if let Some(b) = &r.body {
            o.insert("body".into(), json!(b));
        } else if let Some(f) = &r.file {
            let path = worktree.join(f);
            let bytes = std::fs::read(&path).map_err(|e| format!("cannot read mock file {}: {e}", path.display()))?;
            files.extend_from_slice(&bytes);
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if f.ends_with(".json") {
                o.insert("json".into(), serde_json::from_str(&text).map_err(|e| format!("{}: not JSON: {e}", path.display()))?);
            } else {
                o.insert("body".into(), json!(text));
            }
        }
    }
    if let Some(d) = m.delay_ms {
        o.insert("delay".into(), json!(d));
    }
    if let Some(f) = &m.fail {
        o.insert("abort".into(), json!(f));
    }
    if m.passthrough {
        o.insert("passthrough".into(), json!(true));
    }
    if let Some(p) = &m.patch {
        o.insert("patch".into(), serde_json::to_value(p).map_err(|e| e.to_string())?);
    }
    if let Some(h) = &m.hold {
        o.insert("hold".into(), json!(h));
    }
    Ok(json!({ "mock": Value::Object(o) }))
}

fn eval_step(script: &str) -> Value {
    json!({ "eval": { "expression": script } })
}

fn js(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

fn storage_script(s: &super::model::Storage, extra: &[super::model::Cookie]) -> Option<String> {
    let cookies: Vec<&super::model::Cookie> = extra.iter().chain(s.cookies.iter()).collect();
    if cookies.is_empty() && s.local_storage.is_empty() && s.session_storage.is_empty() {
        return None;
    }
    let mut out = String::from("(() => {\n");
    for c in cookies {
        let mut v = format!("{}={}", c.name, c.value);
        v.push_str(&format!("; path={}", c.path.as_deref().unwrap_or("/")));
        if let Some(d) = &c.domain {
            v.push_str(&format!("; domain={d}"));
        }
        if c.remove {
            v.push_str("; max-age=0");
        } else if let Some(m) = c.max_age {
            v.push_str(&format!("; max-age={m}"));
        }
        if let Some(ss) = &c.same_site {
            v.push_str(&format!("; samesite={ss}"));
        }
        if c.secure {
            v.push_str("; secure");
        }
        out.push_str(&format!("document.cookie = {};\n", js(&v)));
    }
    for (area, map) in [("localStorage", &s.local_storage), ("sessionStorage", &s.session_storage)] {
        for (k, v) in map {
            match v {
                Some(v) => out.push_str(&format!("{area}.setItem({}, {});\n", js(k), js(v))),
                None => out.push_str(&format!("{area}.removeItem({});\n", js(k))),
            }
        }
    }
    out.push_str("return true; })()");
    Some(out)
}

fn form_script(selector: &str, value: &FormValue) -> String {
    format!(
        r#"(() => {{
  const el = document.querySelector({sel});
  if (!el) throw new Error('no element matches ' + {sel});
  const value = {val};
  const fire = () => {{ el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); }};
  if (typeof value === 'boolean') {{ if (el.checked !== value) el.click(); return true; }}
  if (Array.isArray(value)) {{ for (const o of el.options) o.selected = value.includes(o.value); fire(); return true; }}
  const proto = el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
  fire();
  return true;
}})()"#,
        sel = js(&selector),
        val = js(value)
    )
}

fn dialog_script(d: &DialogOpen) -> String {
    format!(
        r#"(() => {{
  const d = document.querySelector({sel});
  if (!d) throw new Error('no dialog matches ' + {sel});
  if (d.open) return true;
  if ({modal} && typeof d.showModal === 'function') d.showModal();
  else if (typeof d.show === 'function') d.show();
  else d.setAttribute('open', '');
  return true;
}})()"#,
        sel = js(&d.selector),
        modal = d.modal
    )
}

/// Page script for forced pseudo-states: Pyro has no `CSS.forcePseudoState`, so each style
/// rule that mentions `:hover`, `:focus`, `:focus-visible`, `:focus-within` or `:active` gets a
/// twin whose pseudo-class is an attribute selector (`[data-pyro-force~="hover"]`, the same
/// specificity), and the element gets the attribute.
const PSEUDO_RULES: &str = r#"(() => {
  if (window.__pyroForceRules) return true;
  window.__pyroForceRules = true;
  const re = /:(hover|focus-visible|focus-within|focus|active)(?![\w-])/g;
  const walk = (rules, out) => {
    for (const r of rules) {
      if (r.cssRules && !r.selectorText) walk(r.cssRules, out);
      else if (r.selectorText && re.test(r.selectorText)) { re.lastIndex = 0; out.push(r); }
      re.lastIndex = 0;
    }
  };
  for (const sheet of [...document.styleSheets]) {
    let rules; try { rules = sheet.cssRules; } catch { continue; }
    const hits = []; walk(rules, hits);
    for (const r of hits) {
      const twin = r.cssText.replace(re, (_, p) => '[data-pyro-force~="' + p + '"]');
      try { r.parentRule ? r.parentRule.insertRule(twin, r.parentRule.cssRules.length) : r.parentStyleSheet.insertRule(twin, r.parentStyleSheet.cssRules.length); } catch {}
    }
  }
  return true;
})()"#;

fn pseudo_script(selector: &str, pseudos: &[String]) -> String {
    format!(
        r#"(() => {{
  const el = document.querySelector({sel});
  if (!el) throw new Error('no element matches ' + {sel});
  el.setAttribute('data-pyro-force', {list});
  return true;
}})()"#,
        sel = js(&selector),
        list = js(&pseudos.join(" "))
    )
}

fn scroll_script(selector: &str, s: &super::model::Scroll) -> String {
    if selector == "window" {
        format!("(() => {{ window.scrollTo({}, {}); return true; }})()", s.x, s.y)
    } else {
        format!(
            "(() => {{ const el = document.querySelector({}); if (!el) throw new Error('no element matches ' + {}); el.scrollLeft = {}; el.scrollTop = {}; return true; }})()",
            js(&selector),
            js(&selector),
            s.x,
            s.y
        )
    }
}

/// Emulation that has to be in place before the app's own scripts run.
fn init_script(e: &Environment) -> Option<String> {
    let mut s = String::new();
    if let Some(l) = &e.locale {
        s.push_str(&format!(
            r#"{{ const L = {l};
  Object.defineProperty(Navigator.prototype, 'language', {{ get: () => L, configurable: true }});
  Object.defineProperty(Navigator.prototype, 'languages', {{ get: () => [L], configurable: true }});
  for (const name of ['NumberFormat', 'DateTimeFormat', 'Collator', 'PluralRules', 'RelativeTimeFormat', 'ListFormat']) {{
    const Orig = Intl[name]; if (!Orig) continue;
    const Wrapped = function (locales, options) {{ return new Orig(locales === undefined ? L : locales, options); }};
    Wrapped.prototype = Orig.prototype; Wrapped.supportedLocalesOf = Orig.supportedLocalesOf.bind(Orig);
    Intl[name] = Wrapped;
  }}
  for (const [proto, names] of [[Date.prototype, ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString']], [Number.prototype, ['toLocaleString']]]) {{
    for (const n of names) {{ const o = proto[n]; proto[n] = function (l, opts) {{ return o.call(this, l === undefined ? L : l, opts); }}; }}
  }} }}
"#,
            l = js(l)
        ));
    }
    if let Some(tz) = &e.time_zone {
        s.push_str(&format!(
            r#"{{ const TZ = {tz};
  const O = Intl.DateTimeFormat;
  const W = function (l, o) {{ return new O(l, Object.assign({{ timeZone: TZ }}, o)); }};
  W.prototype = O.prototype; W.supportedLocalesOf = O.supportedLocalesOf.bind(O);
  Intl.DateTimeFormat = W;
  for (const n of ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString']) {{ const o = Date.prototype[n]; Date.prototype[n] = function (l, opts) {{ return o.call(this, l, Object.assign({{ timeZone: TZ }}, opts)); }}; }}
  const parts = (d) => Object.fromEntries(new O('en-US', {{ timeZone: TZ, hourCycle: 'h23', year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' }}).formatToParts(d).map((p) => [p.type, +p.value]));
  Date.prototype.getTimezoneOffset = function () {{ const p = parts(this); return Math.round((Date.UTC(p.year, p.month - 1, p.day, p.hour, p.minute, p.second) - Math.floor(this.getTime() / 1000) * 1000) / -60000); }};
  const get = (k) => function () {{ const p = parts(this); return {{ FullYear: p.year, Month: p.month - 1, Date: p.day, Hours: p.hour, Minutes: p.minute, Seconds: p.second }}[k]; }};
  for (const k of ['FullYear', 'Month', 'Date', 'Hours', 'Minutes', 'Seconds']) Date.prototype['get' + k] = get(k);
  }}
"#,
            tz = js(tz)
        ));
    }
    if let Some(c) = &e.frozen_clock {
        s.push_str(&format!(
            r#"{{ const T = Date.parse({c}); const D = Date;
  if (!Number.isNaN(T)) {{
    const F = function (...a) {{ return a.length ? new D(...a) : new D(T); }};
    F.prototype = D.prototype; F.now = () => T; F.parse = D.parse; F.UTC = D.UTC;
    window.Date = F;
  }} }}
"#,
            c = js(c)
        ));
    }
    if let Some(g) = &e.geolocation {
        s.push_str(&format!(
            r#"{{ const pos = {{ coords: {{ latitude: {lat}, longitude: {lon}, accuracy: {acc}, altitude: null, altitudeAccuracy: null, heading: null, speed: null }}, timestamp: Date.now() }};
  Object.defineProperty(navigator, 'geolocation', {{ configurable: true, value: {{
    getCurrentPosition: (ok) => setTimeout(() => ok(pos), 0),
    watchPosition: (ok) => {{ setTimeout(() => ok(pos), 0); return 1; }},
    clearWatch: () => {{}},
  }} }}); }}
"#,
            lat = g.latitude,
            lon = g.longitude,
            acc = g.accuracy.unwrap_or(10.0)
        ));
    }
    if !e.permissions.is_empty() {
        s.push_str(&format!(
            r#"{{ const P = {perms};
  const query = (d) => Promise.resolve(Object.assign(new EventTarget(), {{ name: d && d.name, state: (d && P[d.name]) || 'prompt', onchange: null }}));
  Object.defineProperty(navigator, 'permissions', {{ configurable: true, value: {{ query }} }});
  if (typeof Notification === 'function') try {{ Object.defineProperty(Notification, 'permission', {{ configurable: true, get: () => ({{ granted: 'granted', denied: 'denied' }})[P.notifications] || 'default' }}); }} catch {{}} }}
"#,
            perms = js(&e.permissions)
        ));
    }
    if s.is_empty() { None } else { Some(format!("(() => {{\n{s}}})();")) }
}

fn media_step(e: &Environment) -> Option<Value> {
    if e.color_scheme.is_none() && e.reduced_motion.is_none() {
        return None;
    }
    let mut m = serde_json::Map::new();
    if let Some(c) = &e.color_scheme {
        m.insert("colorScheme".into(), json!(c));
    }
    if let Some(r) = &e.reduced_motion {
        m.insert("reducedMotion".into(), json!(if *r { "reduce" } else { "no-preference" }));
    }
    Some(json!({ "media": Value::Object(m) }))
}

fn env_is_set(e: &Environment) -> bool {
    *e != Environment::default()
}

fn ui_steps(plan: &mut Plan, ui: &Ui, steps: &[Step], app_url: &str) {
    let push = |plan: &mut Plan, part: &'static str, label: String, step: Value| {
        plan.setup.push(step);
        plan.labels.push((part, label));
    };
    for (sel, v) in &ui.forms {
        push(plan, "ui", format!("fill {sel}"), eval_step(&form_script(sel, v)));
    }
    for s in steps {
        push(plan, "steps", s.describe(), step_json(s, app_url));
    }
    for d in ui.dialogs.iter().filter(|d| d.open) {
        push(plan, "ui", format!("open dialog {}", d.selector), eval_step(&dialog_script(d)));
    }
    if ui.pseudo.values().any(|v| !v.is_empty()) {
        push(plan, "ui", "forced pseudo-states".into(), eval_step(PSEUDO_RULES));
    }
    for (sel, p) in ui.pseudo.iter().filter(|(_, v)| !v.is_empty()) {
        push(plan, "ui", format!("force {} on {sel}", p.join(" ")), eval_step(&pseudo_script(sel, p)));
    }
    for (sel, sc) in &ui.scroll {
        push(plan, "ui", format!("scroll {sel}"), eval_step(&scroll_script(sel, sc)));
    }
}

/// The profile of a State: `stored` is the State as stored (its differences from its base),
/// `effective` the resolved one. On failure: the part and the reason.
pub fn compile(stored: &State, effective: &State, app_url: &str, worktree: &std::path::Path) -> Result<Plan, (&'static str, String)> {
    let mut plan = Plan {
        viewport: effective.environment.viewport.as_ref().map_or((1280, 900), |v| (v.width, v.height)),
        init_scripts: init_script(&effective.environment).into_iter().collect(),
        setup: Vec::new(),
        labels: Vec::new(),
        files: Vec::new(),
    };
    let reload = stored.route.is_some()
        || !stored.network.is_empty()
        || stored.storage != super::model::Storage::default()
        || stored.auth.is_some()
        || env_is_set(&stored.environment);
    if !reload {
        ui_steps(&mut plan, &stored.ui, &stored.steps, app_url);
        return Ok(plan);
    }
    let push = |plan: &mut Plan, part: &'static str, label: String, step: Value| {
        plan.setup.push(step);
        plan.labels.push((part, label));
    };
    for m in &stored.network {
        push(&mut plan, "network", format!("unmock {}", m.key()), json!({ "unmock": { "url": pattern(&m.matcher) } }));
        if !m.off {
            let step = mock_json(m, worktree, &mut plan.files).map_err(|e| ("network", e))?;
            push(&mut plan, "network", format!("mock {}", m.key()), step);
        }
    }
    if let Some(media) = media_step(&effective.environment) {
        if env_is_set(&stored.environment) {
            push(&mut plan, "environment", "color scheme and motion".into(), media);
        }
    }
    if let Some(v) = &stored.environment.viewport {
        push(&mut plan, "environment", "viewport".into(), json!({ "viewport": { "width": v.width, "height": v.height } }));
    }
    let auth_cookies = match &stored.auth {
        Some(Auth::Cookies { cookies, .. }) => cookies.clone(),
        _ => Vec::new(),
    };
    if let Some(script) = storage_script(&stored.storage, &auth_cookies) {
        let part = if stored.auth.is_some() && stored.storage == super::model::Storage::default() { "auth" } else { "storage" };
        push(&mut plan, part, "cookies and web storage".into(), eval_step(&script));
    }
    if let Some(Auth::Login { name, route, steps }) = &stored.auth {
        if let Some(r) = route {
            push(&mut plan, "auth", format!("open the login page of {name}"), json!({ "goto": { "url": absolute(app_url, Some(r)) } }));
        }
        for s in steps {
            push(&mut plan, "auth", format!("sign in as {name}: {}", s.describe()), step_json(s, app_url));
        }
        push(&mut plan, "auth", format!("wait for the sign-in of {name}"), json!({ "idle": { "timeout": 3000 } }));
    }
    push(&mut plan, "route", format!("load {}", effective.route.as_deref().unwrap_or("the app")), json!({ "goto": { "url": absolute(app_url, effective.route.as_deref()) } }));
    push(&mut plan, "route", "wait until the app is quiet".into(), json!({ "idle": { "timeout": 3000 } }));
    ui_steps(&mut plan, &effective.ui, &effective.steps, app_url);
    Ok(plan)
}

/// `setup step <i> (<what>): <reason>` from the server: `(i, reason)`.
fn parse_failure(e: &str) -> (Option<usize>, String) {
    let Some(rest) = e.strip_prefix("setup step ") else { return (None, e.to_owned()) };
    let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let reason = rest.split_once("): ").map_or(rest, |(_, r)| r).to_owned();
    (n.parse().ok(), reason)
}

impl Materializer {
    pub fn new() -> Materializer {
        Materializer::default()
    }

    /// The profile id of a State that is ready.
    pub fn profile(&self, id: &str) -> Option<u64> {
        self.view.lock().unwrap().get(id).filter(|(_, s)| s.phase == Phase::Ready).map(|(p, _)| *p)
    }

    pub fn status(&self, id: &str) -> Option<StateStatus> {
        self.view.lock().unwrap().get(id).map(|(_, s)| s.clone())
    }

    /// The server epoch the States were last built for; `None` before the first build. A
    /// different epoch on the server means a new process: every profile id here is void.
    pub fn built_epoch(&self) -> Option<u64> {
        Some(self.built_epoch.load(std::sync::atomic::Ordering::SeqCst)).filter(|e| *e != 0)
    }

    /// Forgets everything built (a new app generation builds again; the profiles are retired
    /// when the server goes).
    pub fn forget(&self, id: &str) {
        self.view.lock().unwrap().remove(id);
    }

    /// Builds the States `ids` (all when `None`) and their bases that are not built yet or
    /// whose hash changed: the root first, then each State after its base, the States of one
    /// depth side by side. `generation` is the app's: bump it on a reload or a branch change.
    /// `on_status` hears each State when it starts building and when it ends.
    pub fn materialize(
        &self,
        store: &Store,
        server: &ForkServer,
        worktree: &std::path::Path,
        generation: u64,
        ids: Option<&[String]>,
        on_status: OnStatus<'_>,
    ) -> Vec<StateStatus> {
        let all = store.all();
        let mut wanted: Vec<String> = match ids {
            Some(ids) => ids.to_vec(),
            None => {
                let mut v: Vec<String> = all.keys().cloned().collect();
                v.sort();
                v
            }
        };
        // Bases first, and the bases of the bases.
        let mut seen: HashSet<String> = HashSet::new();
        let mut order: Vec<(usize, String)> = Vec::new();
        let mut i = 0;
        while i < wanted.len() {
            let id = wanted[i].clone();
            i += 1;
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(base) = all.get(&id).and_then(|s| s.base.clone()) {
                wanted.push(base);
            }
        }
        for id in &seen {
            if let Ok(c) = super::model::chain(&all, id) {
                order.push((c.len(), id.clone()));
            }
        }
        order.sort();
        let status = |id: &str, phase, part: &str, message: String, build_ms, cached, hash: u64| StateStatus {
            id: id.to_owned(),
            phase,
            message,
            part: part.to_owned(),
            build_ms,
            cached,
            hash: format!("{hash:016x}"),
        };
        let mut results: Vec<StateStatus> = Vec::new();
        let emit = |s: &StateStatus, profile: u64| {
            self.view.lock().unwrap().insert(s.id.clone(), (profile, s.clone()));
            on_status(s);
        };
        let fail_all = |msg: String, part: &str, order: &[(usize, String)], results: &mut Vec<StateStatus>| {
            for (_, id) in order {
                let s = status(id, Phase::Failed, part, msg.clone(), 0.0, false, 0);
                emit(&s, 0);
                results.push(s);
            }
        };
        let Some(app_url) = server.app_url() else {
            fail_all("the workspace has no dev server URL".into(), "app", &order, &mut results);
            return results;
        };
        let (srv, epoch) = match server.server() {
            Ok(x) => x,
            Err(e) => {
                fail_all(e, "app", &order, &mut results);
                return results;
            }
        };
        let mut cache = self.cache.lock().unwrap();
        if cache.epoch != epoch {
            // A new server process (it was restarted or died): its profile ids start again, so
            // nothing built on the old one, in the cache or in the view, means anything.
            *cache = Cache { epoch, ..Cache::default() };
            self.view.lock().unwrap().clear();
        }
        self.built_epoch.store(epoch, std::sync::atomic::Ordering::SeqCst);
        // The root profile: the app, loaded once.
        let root_hash = hash_of(&[app_url.as_bytes(), &generation.to_le_bytes(), &COMPILER.to_le_bytes()]);
        let root_content = hash_of(&[app_url.as_bytes(), &COMPILER.to_le_bytes()]);
        let root = match cache.root {
            Some((h, p)) if h == root_hash => Ok(p),
            old => {
                if let Some((_, p)) = old {
                    // Everything built on the old root is void.
                    let drained: Vec<_> = cache.states.drain().collect();
                    for (_, b) in drained {
                        if b.profile != 0 {
                            cache.retired.push(b.profile);
                        }
                    }
                    self.view.lock().unwrap().clear();
                    cache.retired.push(p);
                }
                // The server finds a profile of the same definition booted and answers with it
                // (see `fork-mode.md`): without something in the definition that changes with the
                // app, the new root would be the old page, and retiring the old root would retire it.
                srv.register_profile(&app_url, (1280, 900), None, json!([]), &[generation_mark(generation)]).and_then(|p| srv.wait_profile(p, Duration::from_secs(60)).map(|()| p))
            }
        };
        let root = match root {
            Ok(p) => {
                cache.root = Some((root_hash, p));
                p
            }
            Err(e) => {
                cache.root = None;
                drop(cache);
                fail_all(format!("the app did not load at {app_url}: {e}"), "app", &order, &mut results);
                return results;
            }
        };
        let mut levels: Vec<Vec<String>> = Vec::new();
        for (depth, id) in &order {
            if levels.len() < *depth {
                levels.resize(*depth, Vec::new());
            }
            levels[depth - 1].push(id.clone());
        }
        for level in levels {
            // Plan every State of the level, register the ones that changed, then wait for all.
            struct Pending {
                id: String,
                hash: u64,
                content: u64,
                labels: Vec<(&'static str, String)>,
                profile: u64,
                started: Instant,
            }
            let mut pending: Vec<Pending> = Vec::new();
            for id in level {
                let stored = &all[&id];
                let base_hash_profile = match &stored.base {
                    None => Some((root_hash, root)),
                    Some(b) => cache.states.get(b).filter(|x| x.status.phase == Phase::Ready).map(|x| (x.hash, x.profile)),
                };
                let base_content = match &stored.base {
                    None => root_content,
                    Some(b) => cache.states.get(b).map_or(0, |x| x.content),
                };
                let Some((base_hash, base_profile)) = base_hash_profile else {
                    let b = stored.base.clone().unwrap_or_default();
                    let s = status(&id, Phase::Failed, "base", format!("the base State {b:?} is not ready"), 0.0, false, 0);
                    emit(&s, 0);
                    cache.states.insert(id.clone(), Built { hash: 0, content: 0, profile: 0, status: s.clone() });
                    results.push(s);
                    continue;
                };
                let effective = match store.resolve(&id) {
                    Ok(e) => e,
                    Err(e) => {
                        let s = status(&id, Phase::Failed, "base", e.to_string(), 0.0, false, 0);
                        emit(&s, 0);
                        results.push(s);
                        continue;
                    }
                };
                // Page-script emulation (locale, clock, ...) has to be in place before the app's
                // own scripts run, and Pyro installs a profile's `initScripts` only on a page it
                // boots itself, never on a fork of a base's page. Such a State is a profile of its
                // own (no `base`): it boots the app with the scripts and replays its whole
                // effective State.
                let standalone = init_script(&effective.environment).is_some();
                let (base_hash, base_profile, base_content) = if standalone { (root_hash, root, root_content) } else { (base_hash, base_profile, base_content) };
                let full = State { base: None, ..effective.clone() };
                let plan = match compile(if standalone { &full } else { stored }, &effective, &app_url, worktree) {
                    Ok(p) => p,
                    Err((part, msg)) => {
                        let s = status(&id, Phase::Failed, part, msg, 0.0, false, 0);
                        emit(&s, 0);
                        cache.states.insert(id.clone(), Built { hash: 0, content: 0, profile: 0, status: s.clone() });
                        results.push(s);
                        continue;
                    }
                };
                let hash = hash_of(&[
                    &base_hash.to_le_bytes(),
                    serde_json::to_string(&json!([plan.setup, plan.init_scripts, plan.viewport])).unwrap_or_default().as_bytes(),
                    &plan.files,
                ]);
                let content = hash_of(&[
                    &base_content.to_le_bytes(),
                    serde_json::to_string(&json!([plan.setup, plan.init_scripts, plan.viewport])).unwrap_or_default().as_bytes(),
                    &plan.files,
                ]);
                if let Some(b) = cache.states.get(&id) {
                    if b.hash == hash && b.status.phase == Phase::Ready {
                        let mut s = b.status.clone();
                        s.cached = true;
                        s.build_ms = 0.0;
                        self.view.lock().unwrap().insert(id.clone(), (b.profile, s.clone()));
                        results.push(s);
                        continue;
                    }
                }
                let s = status(&id, Phase::Building, "", String::new(), 0.0, false, content);
                emit(&s, 0);
                let started = Instant::now();
                // A State of its own (no base) has the root's definition plus its scripts: the
                // generation keeps it from being found as a page of the app as it was.
                let mut scripts = plan.init_scripts.clone();
                if standalone {
                    scripts.push(generation_mark(generation));
                }
                match srv.register_profile(&app_url, plan.viewport, if standalone { None } else { Some(base_profile) }, Value::Array(plan.setup.clone()), &scripts) {
                    Ok(profile) => {
                        if let Some(old) = cache.states.remove(&id) {
                            if old.profile != 0 {
                                cache.retired.push(old.profile);
                            }
                        }
                        pending.push(Pending { id, hash, content, labels: plan.labels, profile, started });
                    }
                    Err(e) => {
                        let s = status(&id, Phase::Failed, "app", e, 0.0, false, content);
                        emit(&s, 0);
                        cache.states.insert(id.clone(), Built { hash, content, profile: 0, status: s.clone() });
                        results.push(s);
                    }
                }
            }
            let waited: Vec<(Pending, Result<(), String>, f64)> = std::thread::scope(|scope| {
                let handles: Vec<_> = pending
                    .into_iter()
                    .map(|p| {
                        let srv = srv.clone();
                        scope.spawn(move || {
                            let r = srv.wait_profile(p.profile, Duration::from_secs(90));
                            let ms = p.started.elapsed().as_secs_f64() * 1000.0;
                            (p, r, ms)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().expect("wait thread")).collect()
            });
            for (p, r, ms) in waited {
                let s = match r {
                    Ok(()) => status(&p.id, Phase::Ready, "", String::new(), ms, false, p.content),
                    Err(e) => {
                        let (step, reason) = parse_failure(&e);
                        let (part, what) = step.and_then(|i| p.labels.get(i)).map_or(("app", String::new()), |(part, l)| (*part, l.clone()));
                        let message = if what.is_empty() { reason } else { format!("{what}: {reason}") };
                        status(&p.id, Phase::Failed, part, message, ms, false, p.content)
                    }
                };
                emit(&s, if s.phase == Phase::Ready { p.profile } else { 0 });
                cache.states.insert(p.id.clone(), Built { hash: p.hash, content: p.content, profile: p.profile, status: s.clone() });
                results.push(s);
            }
        }
        // Retire what was replaced. A profile with others built on it stays until they are
        // gone: go round until a round retires nothing. A profile a State still uses (two States
        // of one definition share a profile) is not retired.
        let live: HashSet<u64> = cache.states.values().map(|b| b.profile).chain(cache.root.map(|(_, p)| p)).collect();
        let mut retired = std::mem::take(&mut cache.retired);
        retired.retain(|p| !live.contains(p));
        retired.sort_unstable();
        retired.dedup();
        loop {
            let before = retired.len();
            retired.retain(|p| srv.unregister_profile(*p).is_err());
            if retired.is_empty() || retired.len() == before {
                break;
            }
        }
        cache.retired = retired;
        drop(cache);
        results.sort_by(|a, b| a.id.cmp(&b.id));
        results
    }
}

/// A script that does nothing, in the definition of the profiles a new generation of the app
/// boots: it tells the server these are not the profiles of the generation before.
fn generation_mark(generation: u64) -> String {
    format!("/* pyro-studio: app generation {generation} */")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::states::model::{FormValue, MockMatch, Respond, Scroll};
    use std::path::Path;

    fn s(id: &str) -> State {
        State { version: 1, id: id.into(), name: id.into(), ..State::default() }
    }

    #[test]
    fn absolute_urls() {
        assert_eq!(absolute("http://127.0.0.1:5173/app/", Some("/orders")), "http://127.0.0.1:5173/orders");
        assert_eq!(absolute("http://h:1", Some("x?y=1")), "http://h:1/x?y=1");
        assert_eq!(absolute("http://h:1/a", None), "http://h:1/a");
        assert_eq!(absolute("http://h:1", Some("https://e.com/z")), "https://e.com/z");
    }

    #[test]
    fn a_ui_only_state_does_not_reload() {
        let mut d = s("d");
        d.base = Some("b".into());
        d.ui.forms.insert("#q".into(), FormValue::Text("x".into()));
        d.ui.scroll.insert("window".into(), Scroll { x: 0.0, y: 50.0 });
        let p = compile(&d, &d, "http://h:1/", Path::new("/tmp")).unwrap();
        assert!(!p.setup.iter().any(|v| v.get("goto").is_some()));
        assert_eq!(p.setup.len(), 2);
        assert_eq!(p.labels[0].0, "ui");
    }

    #[test]
    fn a_network_state_reloads_and_replays_effective_ui() {
        let mut base = s("b");
        base.ui.forms.insert("#a".into(), FormValue::Checked(true));
        let mut d = s("d");
        d.base = Some("b".into());
        d.network = vec![Mock {
            matcher: MockMatch { method: Some("GET".into()), url: "/api/items".into(), regex: false },
            respond: Some(Respond { status: Some(500), ..Respond::default() }),
            ..Mock::default()
        }];
        let mut all = std::collections::HashMap::new();
        all.insert("b".to_owned(), base);
        all.insert("d".to_owned(), d.clone());
        let eff = super::super::model::resolve(&all, "d").unwrap();
        let p = compile(&d, &eff, "http://h:1/", Path::new("/tmp")).unwrap();
        let kinds: Vec<&str> = p.setup.iter().map(|v| v.as_object().unwrap().keys().next().unwrap().as_str()).collect();
        assert_eq!(kinds, ["unmock", "mock", "goto", "idle", "eval"]);
        assert_eq!(p.setup[1]["mock"]["status"], 500);
        assert_eq!(p.setup[1]["mock"]["method"], "GET");
    }

    #[test]
    fn init_scripts_only_when_needed() {
        assert!(init_script(&Environment::default()).is_none());
        let e = Environment { locale: Some("de-DE".into()), frozen_clock: Some("2030-01-02T03:04:05Z".into()), ..Environment::default() };
        let s = init_script(&e).unwrap();
        assert!(s.contains("de-DE") && s.contains("2030-01-02"));
    }

    #[test]
    fn failures_map_to_steps() {
        assert_eq!(parse_failure("setup step 2 (Click {\"a\":1}): timed out after 5000 ms"), (Some(2), "timed out after 5000 ms".to_owned()));
        assert_eq!(parse_failure("the page did not load"), (None, "the page did not load".to_owned()));
    }

    #[test]
    fn hash_changes_with_content_only() {
        assert_eq!(hash_of(&[b"a", b"b"]), hash_of(&[b"a", b"b"]));
        assert_ne!(hash_of(&[b"a", b"b"]), hash_of(&[b"ab"]));
    }
}

