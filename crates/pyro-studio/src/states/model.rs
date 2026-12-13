//! The State model: what a State is, how a derived State overrides its base, and how parts of
//! a State are exported and pasted. Pure data (serde JSON), no I/O.
//!
//! ## File format (version 1)
//!
//! One JSON object per State, fields in the order of [`State`], empty parts left out. A State
//! with a `base` stores only its differences. Example (`<worktree>/.pyro-studio/states/home-empty.json`):
//!
//! ```json
//! {
//!   "version": 1,
//!   "id": "home-empty",
//!   "name": "Home, empty",
//!   "base": "home",
//!   "network": [
//!     { "match": { "method": "GET", "url": "/api/items" }, "respond": { "status": 200, "json": [] } }
//!   ],
//!   "ui": { "forms": { "#q": "pandas" }, "scroll": { "window": { "x": 0, "y": 120 } } },
//!   "notes": "What the list shows with no data."
//! }
//! ```
//!
//! ## Merge rules (base + overrides), per part
//!
//! | Part | Key | Rule |
//! | --- | --- | --- |
//! | `route` | | the derived one replaces the base's |
//! | `network` | `method url` (+ `regex`) | a derived mock replaces the base mock with the same key, else it is added; `off: true` removes the inherited one |
//! | `storage.cookies` | `name` (+ domain, path) | replaces by key; `remove: true` deletes the inherited one |
//! | `storage.localStorage`, `sessionStorage` | the key | replaces by key; a `null` value deletes the inherited one |
//! | `auth` | | the derived one replaces the whole auth; `{"kind": "none"}` signs out |
//! | `environment` | each field | a field the derived State sets replaces the base's; `permissions` merge by name |
//! | `ui.forms`, `ui.pseudo`, `ui.scroll` | the selector (`window` for the page's scroll) | replaces by key; `null`/empty removes the inherited one |
//! | `ui.dialogs` | the selector | added (union); `{"selector": ..., "open": false}` closes an inherited one |
//! | `steps` | | appended: the base's steps run first, then the derived State's |
//! | `notes` | | the derived one replaces the base's when it is not empty |
//!
//! Editing a base changes every State derived from it, since a derived State holds no copy.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The format version this code writes. A file with a newer one is refused, not guessed at.
pub const FORMAT_VERSION: u32 = 1;

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

fn version_one() -> u32 {
    FORMAT_VERSION
}

/// A State: one situation of the app a screen can be shown in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    #[serde(default = "version_one")]
    pub version: u32,
    pub id: String,
    pub name: String,
    /// The State this one is derived from; it stores only its differences from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Where in the app: a path (`/orders/42?tab=2`) on the app's origin, or an absolute URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<Mock>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub storage: Storage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub environment: Environment,
    #[serde(default, skip_serializing_if = "is_default")]
    pub ui: Ui,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// A State in a list: enough to draw a row and to know what it changes. `states_ffi::StateInfo`
/// (Swift) and the daemon's `states.*` messages are both made from it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSummary {
    pub id: String,
    pub name: String,
    /// The State it is derived from.
    pub base: Option<String>,
    pub route: Option<String>,
    /// How many mocks, storage entries, form values, steps ... this State itself holds (its differences).
    pub mocks: u32,
    pub storage_entries: u32,
    pub has_auth: bool,
    pub has_environment: bool,
    pub form_values: u32,
    pub forced_pseudo_states: u32,
    pub steps: u32,
    pub notes: String,
}

impl State {
    pub fn summary(&self) -> StateSummary {
        StateSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            base: self.base.clone(),
            route: self.route.clone(),
            mocks: self.network.len() as u32,
            storage_entries: (self.storage.cookies.len() + self.storage.local_storage.len() + self.storage.session_storage.len()) as u32,
            has_auth: self.auth.is_some(),
            has_environment: self.environment != Default::default(),
            form_values: self.ui.forms.len() as u32,
            forced_pseudo_states: self.ui.pseudo.len() as u32,
            steps: self.steps.len() as u32,
            notes: self.notes.clone(),
        }
    }
}

/// Which requests a mock answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockMatch {
    /// `GET`, `POST`, ...; any method when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// A substring of the request URL, or a regular expression with `regex: true`.
    pub url: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub regex: bool,
}

/// What a mock answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Respond {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// A text body. Not with `json` or `file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// A JSON body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
    /// A file whose content is the body, relative to the worktree (read when materialized).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// Rewrites the real response (with `passthrough`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// A JSON merge patch (RFC 7396) of a JSON object response, else the new body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// One network mock.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mock {
    #[serde(rename = "match")]
    pub matcher: MockMatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub respond: Option<Respond>,
    /// Milliseconds before the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u32>,
    /// Fail the request with this `Network.ErrorReason` (`Failed`, `ConnectionRefused`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail: Option<String>,
    /// Let the request reach the real server (then `patch`, `delay` and `hold` apply to its response).
    #[serde(default, skip_serializing_if = "is_default")]
    pub passthrough: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<Patch>,
    /// Park the request under this name (a loading State: it never answers until released).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    /// In a derived State: remove the inherited mock with this key.
    #[serde(default, skip_serializing_if = "is_default")]
    pub off: bool,
}

impl Mock {
    /// What a derived State's mock replaces: the same method, URL and kind of pattern.
    pub fn key(&self) -> String {
        let m = &self.matcher;
        format!("{} {}{}", m.method.as_deref().map_or("*".to_owned(), str::to_uppercase), m.url, if m.regex { " (regex)" } else { "" })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cookie {
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_site: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub secure: bool,
    /// In a derived State: remove the inherited cookie with this name.
    #[serde(default, skip_serializing_if = "is_default")]
    pub remove: bool,
}

impl Cookie {
    fn key(&self) -> String {
        format!("{}|{}|{}", self.name, self.domain.as_deref().unwrap_or(""), self.path.as_deref().unwrap_or("/"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cookies: Vec<Cookie>,
    /// `null` in a derived State deletes the inherited key.
    #[serde(default, rename = "localStorage", skip_serializing_if = "BTreeMap::is_empty")]
    pub local_storage: BTreeMap<String, Option<String>>,
    #[serde(default, rename = "sessionStorage", skip_serializing_if = "BTreeMap::is_empty")]
    pub session_storage: BTreeMap<String, Option<String>>,
}

/// Who is signed in: a named login (a setup that signs in) or stored cookies.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Auth {
    /// Signed out (overrides an inherited login).
    None,
    /// Runs `steps` on `route` (the login page) once, before the State's own route loads.
    Login {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        steps: Vec<Step>,
    },
    /// A session held in cookies (a person's, pasted, or the app's test account).
    Cookies { name: String, cookies: Vec<Cookie> },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Geolocation {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    /// The size the app is first loaded at. A frame opened at another size resizes the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<Viewport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpr: Option<f64>,
    /// `light` or `dark`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<String>,
    /// A BCP 47 tag (`de-DE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// An IANA name (`Europe/Ljubljana`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// An ISO 8601 instant the page's clock stands at (`Date.now()` and `new Date()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_clock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geolocation: Option<Geolocation>,
    /// `geolocation`, `notifications`, ... to `granted`, `denied` or `prompt`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permissions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reduced_motion: Option<bool>,
}

/// A value to pre-fill a form control with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FormValue {
    /// A text input, textarea or select.
    Text(String),
    /// A checkbox or radio.
    Checked(bool),
    /// A multiple select.
    Many(Vec<String>),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scroll {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogOpen {
    /// A `<dialog>` selector.
    pub selector: String,
    /// `showModal()` (default) or `show()`.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub modal: bool,
    /// In a derived State: `false` closes an inherited one.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub open: bool,
}

fn yes() -> bool {
    true
}
fn is_yes(v: &bool) -> bool {
    *v
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    /// Control selector to value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub forms: BTreeMap<String, FormValue>,
    /// Element selector to forced pseudo-classes: `hover`, `focus`, `active`, `focus-visible`, `focus-within`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pseudo: BTreeMap<String, Vec<String>>,
    /// `window` or an element selector to its scroll position.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scroll: BTreeMap<String, Scroll>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dialogs: Vec<DialogOpen>,
}

/// Where a step acts: exactly one of the fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The accessible name (with `role`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
}

/// One interaction replayed to reach the State.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "camelCase", deny_unknown_fields)]
pub enum Step {
    Click { target: Target },
    Hover { target: Target },
    Fill { target: Target, value: String },
    Check { target: Target },
    Uncheck { target: Target },
    /// A key or chord at the focused element, or at `target` when given.
    Press { key: String, #[serde(default, skip_serializing_if = "Option::is_none")] target: Option<Target> },
    /// Text typed key by key at the focused element.
    Type { text: String },
    /// Waits for `target` to be visible, or `ms` milliseconds, or the page to go quiet.
    Wait {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Target>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ms: Option<u32>,
    },
    /// Navigates to a route (a full load).
    Goto { route: String },
}

impl Step {
    /// A short phrase for status messages.
    pub fn describe(&self) -> String {
        fn t(t: &Target) -> String {
            serde_json::to_string(t).unwrap_or_default()
        }
        match self {
            Step::Click { target } => format!("click {}", t(target)),
            Step::Hover { target } => format!("hover {}", t(target)),
            Step::Fill { target, value } => format!("fill {} with {value:?}", t(target)),
            Step::Check { target } => format!("check {}", t(target)),
            Step::Uncheck { target } => format!("uncheck {}", t(target)),
            Step::Press { key, .. } => format!("press {key}"),
            Step::Type { text } => format!("type {text:?}"),
            Step::Wait { target: Some(x), .. } => format!("wait for {}", t(x)),
            Step::Wait { ms: Some(ms), .. } => format!("wait {ms} ms"),
            Step::Wait { .. } => "wait until quiet".into(),
            Step::Goto { route } => format!("go to {route}"),
        }
    }
}

// ───────────────────────────── merge ─────────────────────────────

/// Why a State could not be resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    Missing(String),
    Cycle(Vec<String>),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::Missing(id) => write!(f, "no State {id:?}"),
            ResolveError::Cycle(ids) => write!(f, "States derive from each other in a circle: {}", ids.join(" -> ")),
        }
    }
}

fn upsert<T, K: Eq + std::hash::Hash>(into: &mut Vec<T>, items: &[T], key: impl Fn(&T) -> K)
where
    T: Clone,
{
    let mut at: HashMap<K, usize> = into.iter().enumerate().map(|(i, x)| (key(x), i)).collect();
    for item in items {
        match at.get(&key(item)) {
            Some(&i) => into[i] = item.clone(),
            None => {
                at.insert(key(item), into.len());
                into.push(item.clone());
            }
        }
    }
}

fn overlay_map<V: Clone>(into: &mut BTreeMap<String, V>, over: &BTreeMap<String, V>) {
    for (k, v) in over {
        into.insert(k.clone(), v.clone());
    }
}

/// `over` on top of `base`, keeping the tombstones (`off`, `remove`, `null`) so the result can
/// itself be a base or an override. Identity and `base` come from `over`.
pub fn overlay(base: &State, over: &State) -> State {
    let mut s = base.clone();
    s.version = FORMAT_VERSION;
    s.id = over.id.clone();
    s.name = over.name.clone();
    s.base = over.base.clone();
    if over.route.is_some() {
        s.route = over.route.clone();
    }
    upsert(&mut s.network, &over.network, Mock::key);
    upsert(&mut s.storage.cookies, &over.storage.cookies, Cookie::key);
    overlay_map(&mut s.storage.local_storage, &over.storage.local_storage);
    overlay_map(&mut s.storage.session_storage, &over.storage.session_storage);
    if over.auth.is_some() {
        s.auth = over.auth.clone();
    }
    let (e, o) = (&mut s.environment, &over.environment);
    macro_rules! take {
        ($($f:ident),*) => {$( if o.$f.is_some() { e.$f = o.$f.clone(); } )*};
    }
    take!(viewport, dpr, color_scheme, locale, time_zone, frozen_clock, geolocation, reduced_motion);
    overlay_map(&mut e.permissions, &o.permissions);
    overlay_map(&mut s.ui.forms, &over.ui.forms);
    overlay_map(&mut s.ui.pseudo, &over.ui.pseudo);
    overlay_map(&mut s.ui.scroll, &over.ui.scroll);
    upsert(&mut s.ui.dialogs, &over.ui.dialogs, |d| d.selector.clone());
    s.steps.extend(over.steps.iter().cloned());
    if !over.notes.is_empty() {
        s.notes = over.notes.clone();
    }
    s
}

/// Drops what only marks a removal, once nothing is left to remove from.
fn strip_tombstones(s: &mut State) {
    s.base = None;
    s.network.retain(|m| !m.off);
    s.storage.cookies.retain(|c| !c.remove);
    s.storage.local_storage.retain(|_, v| v.is_some());
    s.storage.session_storage.retain(|_, v| v.is_some());
    if matches!(s.auth, Some(Auth::None)) {
        s.auth = None;
    }
    s.ui.pseudo.retain(|_, v| !v.is_empty());
    s.ui.dialogs.retain(|d| d.open);
}

/// The chain of States from the root base down to `id`.
pub fn chain(states: &HashMap<String, State>, id: &str) -> Result<Vec<String>, ResolveError> {
    let mut chain = vec![id.to_owned()];
    let mut seen: HashSet<String> = HashSet::from([id.to_owned()]);
    let mut at = states.get(id).ok_or_else(|| ResolveError::Missing(id.to_owned()))?;
    while let Some(base) = &at.base {
        if !seen.insert(base.clone()) {
            chain.push(base.clone());
            chain.reverse();
            return Err(ResolveError::Cycle(chain));
        }
        at = states.get(base).ok_or_else(|| ResolveError::Missing(base.clone()))?;
        chain.push(base.clone());
    }
    chain.reverse();
    Ok(chain)
}

/// The effective State of `id`: its base chain folded, without tombstones and without `base`.
pub fn resolve(states: &HashMap<String, State>, id: &str) -> Result<State, ResolveError> {
    let ids = chain(states, id)?;
    let mut it = ids.iter().map(|i| &states[i]);
    let mut acc = it.next().expect("a chain has an element").clone();
    for next in it {
        acc = overlay(&acc, next);
    }
    strip_tombstones(&mut acc);
    Ok(acc)
}

// ───────────────────────────── export / import ─────────────────────────────

/// A part of a State that can be copied alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    Route,
    Network,
    Storage,
    Auth,
    Environment,
    Ui,
    Steps,
    Notes,
}

impl Part {
    pub const ALL: [Part; 8] = [Part::Route, Part::Network, Part::Storage, Part::Auth, Part::Environment, Part::Ui, Part::Steps, Part::Notes];

    pub fn parse(s: &str) -> Option<Part> {
        Part::ALL.into_iter().find(|p| p.name() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Part::Route => "route",
            Part::Network => "network",
            Part::Storage => "storage",
            Part::Auth => "auth",
            Part::Environment => "environment",
            Part::Ui => "ui",
            Part::Steps => "steps",
            Part::Notes => "notes",
        }
    }
}

/// What the clipboard holds: a whole State or some parts of one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub format: String,
    pub version: u32,
    /// The parts present; `None` for a whole State (identity and base included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<Part>>,
    pub state: State,
}

pub const CLIP_FORMAT: &str = "pyro-studio-state";

/// `state` cut down to `parts` (all of it when `None`). The identity stays in a whole export.
pub fn extract(state: &State, parts: Option<&[Part]>) -> State {
    let Some(parts) = parts else { return state.clone() };
    let mut out = State { id: state.id.clone(), name: state.name.clone(), version: FORMAT_VERSION, ..State::default() };
    for p in parts {
        match p {
            Part::Route => out.route = state.route.clone(),
            Part::Network => out.network = state.network.clone(),
            Part::Storage => out.storage = state.storage.clone(),
            Part::Auth => out.auth = state.auth.clone(),
            Part::Environment => out.environment = state.environment.clone(),
            Part::Ui => out.ui = state.ui.clone(),
            Part::Steps => out.steps = state.steps.clone(),
            Part::Notes => out.notes = state.notes.clone(),
        }
    }
    out
}

pub fn to_clip_json(state: &State, parts: Option<&[Part]>) -> String {
    let clip = Clip {
        format: CLIP_FORMAT.into(),
        version: FORMAT_VERSION,
        parts: parts.map(<[Part]>::to_vec),
        state: extract(state, parts),
    };
    serde_json::to_string_pretty(&clip).expect("a State serializes")
}

/// Reads clipboard text: a clip, or a bare State file.
pub fn from_clip_json(text: &str) -> Result<Clip, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    if v.get("format").is_some() {
        let clip: Clip = serde_json::from_value(v).map_err(|e| format!("not a State: {e}"))?;
        if clip.format != CLIP_FORMAT {
            return Err(format!("unknown format {:?}", clip.format));
        }
        if clip.version > FORMAT_VERSION {
            return Err(format!("made by a newer Studio (format {})", clip.version));
        }
        return Ok(clip);
    }
    let state: State = serde_json::from_value(v).map_err(|e| format!("not a State: {e}"))?;
    if state.version > FORMAT_VERSION {
        return Err(format!("made by a newer Studio (format {})", state.version));
    }
    Ok(Clip { format: CLIP_FORMAT.into(), version: state.version, parts: None, state })
}

/// Pastes `clip` onto `target` (a stored State): the clip's parts overlay the target's by the
/// merge rules; a whole clip's identity is not pasted.
pub fn paste(target: &State, clip: &Clip) -> State {
    let mut over = extract(&clip.state, clip.parts.as_deref());
    over.id = target.id.clone();
    over.name = target.name.clone();
    over.base = target.base.clone();
    let mut out = overlay(target, &over);
    // `overlay` appends steps and keeps the target's notes unless given: pasting is that.
    out.version = FORMAT_VERSION;
    out
}

/// A file-name safe, lower case id from a name.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_owned();
    if s.is_empty() { "state".into() } else { s }
}

/// The text a State is stored as: pretty-printed, fields in model order, a final newline.
pub fn to_file_text(state: &State) -> String {
    let mut t = serde_json::to_string_pretty(state).expect("a State serializes");
    t.push('\n');
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(id: &str, base: Option<&str>) -> State {
        State { version: 1, id: id.into(), name: id.into(), base: base.map(Into::into), ..State::default() }
    }
    fn mock(url: &str, status: u16) -> Mock {
        Mock { matcher: MockMatch { method: Some("GET".into()), url: url.into(), regex: false }, respond: Some(Respond { status: Some(status), ..Respond::default() }), ..Mock::default() }
    }
    fn map(states: Vec<State>) -> HashMap<String, State> {
        states.into_iter().map(|s| (s.id.clone(), s)).collect()
    }

    #[test]
    fn mocks_merge_by_key_and_off_removes() {
        let mut home = st("home", None);
        home.network = vec![mock("/api/items", 200), mock("/api/me", 200)];
        let mut err = st("err", Some("home"));
        err.network = vec![mock("/api/items", 500), Mock { off: true, ..mock("/api/me", 200) }, mock("/api/new", 201)];
        let r = resolve(&map(vec![home, err]), "err").unwrap();
        let got: Vec<_> = r.network.iter().map(|m| (m.matcher.url.as_str(), m.respond.as_ref().unwrap().status.unwrap())).collect();
        assert_eq!(got, vec![("/api/items", 500), ("/api/new", 201)]);
    }

    #[test]
    fn storage_environment_ui_and_steps_merge() {
        let mut a = st("a", None);
        a.storage.local_storage.insert("theme".into(), Some("light".into()));
        a.storage.local_storage.insert("tour".into(), Some("done".into()));
        a.storage.cookies = vec![Cookie { name: "sid".into(), value: "1".into(), ..Cookie::default() }];
        a.environment.color_scheme = Some("light".into());
        a.environment.locale = Some("en-US".into());
        a.environment.permissions.insert("geolocation".into(), "granted".into());
        a.ui.forms.insert("#q".into(), FormValue::Text("x".into()));
        a.steps = vec![Step::Wait { target: None, ms: Some(1) }];
        a.notes = "base".into();
        let mut b = st("b", Some("a"));
        b.storage.local_storage.insert("theme".into(), Some("dark".into()));
        b.storage.local_storage.insert("tour".into(), None);
        b.storage.cookies = vec![Cookie { name: "sid".into(), remove: true, ..Cookie::default() }];
        b.environment.color_scheme = Some("dark".into());
        b.environment.permissions.insert("notifications".into(), "denied".into());
        b.ui.forms.insert("#q".into(), FormValue::Text("y".into()));
        b.ui.forms.insert("#n".into(), FormValue::Checked(true));
        b.steps = vec![Step::Type { text: "z".into() }];
        let r = resolve(&map(vec![a, b]), "b").unwrap();
        assert_eq!(r.storage.local_storage, BTreeMap::from([("theme".to_owned(), Some("dark".to_owned()))]));
        assert!(r.storage.cookies.is_empty());
        assert_eq!(r.environment.color_scheme.as_deref(), Some("dark"));
        assert_eq!(r.environment.locale.as_deref(), Some("en-US"), "a field the derived State leaves is inherited");
        assert_eq!(r.environment.permissions.len(), 2);
        assert_eq!(r.ui.forms["#q"], FormValue::Text("y".into()));
        assert_eq!(r.ui.forms.len(), 2);
        assert_eq!(r.steps.len(), 2);
        assert!(matches!(r.steps[0], Step::Wait { .. }), "the base's steps run first");
        assert_eq!(r.notes, "base");
        assert_eq!(r.base, None);
    }

    #[test]
    fn editing_the_base_changes_the_derived() {
        let mut home = st("home", None);
        home.route = Some("/".into());
        let d = st("d", Some("home"));
        let mut all = map(vec![home, d]);
        assert_eq!(resolve(&all, "d").unwrap().route.as_deref(), Some("/"));
        all.get_mut("home").unwrap().route = Some("/start".into());
        assert_eq!(resolve(&all, "d").unwrap().route.as_deref(), Some("/start"));
    }

    #[test]
    fn missing_base_and_cycles_are_errors() {
        let all = map(vec![st("a", Some("b")), st("b", Some("a")), st("c", Some("zzz"))]);
        assert!(matches!(resolve(&all, "a"), Err(ResolveError::Cycle(_))));
        assert_eq!(resolve(&all, "c"), Err(ResolveError::Missing("zzz".into())));
        assert_eq!(resolve(&all, "nope"), Err(ResolveError::Missing("nope".into())));
    }

    #[test]
    fn auth_and_dialogs() {
        let mut a = st("a", None);
        a.auth = Some(Auth::Cookies { name: "ann".into(), cookies: vec![] });
        a.ui.dialogs = vec![DialogOpen { selector: "#d".into(), modal: true, open: true }];
        let mut b = st("b", Some("a"));
        b.auth = Some(Auth::None);
        b.ui.dialogs = vec![DialogOpen { selector: "#d".into(), modal: true, open: false }, DialogOpen { selector: "#e".into(), modal: false, open: true }];
        let r = resolve(&map(vec![a, b]), "b").unwrap();
        assert_eq!(r.auth, None);
        assert_eq!(r.ui.dialogs.len(), 1);
        assert_eq!(r.ui.dialogs[0].selector, "#e");
    }

    #[test]
    fn file_text_is_stable_and_minimal() {
        let mut s = st("home-empty", Some("home"));
        s.name = "Home, empty".into();
        s.network = vec![mock("/api/items", 200)];
        let t = to_file_text(&s);
        assert!(t.starts_with("{\n  \"version\": 1,\n  \"id\": \"home-empty\",\n  \"name\": \"Home, empty\",\n  \"base\": \"home\",\n  \"network\""));
        assert!(!t.contains("storage") && !t.contains("steps") && !t.contains("notes"));
        let back: State = serde_json::from_str(&t).unwrap();
        assert_eq!(back, s);
        assert_eq!(to_file_text(&back), t);
    }

    #[test]
    fn export_parts_and_paste() {
        let mut a = st("a", None);
        a.network = vec![mock("/api/items", 500)];
        a.route = Some("/x".into());
        a.storage.local_storage.insert("k".into(), Some("v".into()));
        let text = to_clip_json(&a, Some(&[Part::Network]));
        let clip = from_clip_json(&text).unwrap();
        assert_eq!(clip.parts, Some(vec![Part::Network]));
        assert!(clip.state.route.is_none() && clip.state.storage == Storage::default());
        let mut target = st("t", Some("a"));
        target.network = vec![mock("/api/items", 200), mock("/api/other", 200)];
        target.route = Some("/keep".into());
        let pasted = paste(&target, &clip);
        assert_eq!(pasted.id, "t");
        assert_eq!(pasted.route.as_deref(), Some("/keep"));
        assert_eq!(pasted.network.len(), 2);
        assert_eq!(pasted.network[0].respond.as_ref().unwrap().status, Some(500));
        // A bare State file reads as a whole clip.
        assert_eq!(from_clip_json(&to_file_text(&a)).unwrap().state, a);
        assert!(from_clip_json("{\"version\": 9, \"id\": \"x\", \"name\": \"x\"}").is_err());
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Home, dark, form filled"), "home-dark-form-filled");
        assert_eq!(slug("  ¿?  "), "state");
    }
}
