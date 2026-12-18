//! `Pyro.*`: a native test driver.
//!
//! `Pyro.run` takes a whole scenario, a list of steps (`goto`, `route`, `act`,
//! `check`, `read`, `eval`, `request`), and replies once, when the last step
//! holds or the first one fails, with the values read and the requests the
//! page made meanwhile (`request` steps check that log).
//! `Pyro.act` and `Pyro.expect` are one-step runs. Locators (with `within` and
//! `filter` chains) are resolved against the arena DOM in Rust and the
//! actionability checks (unique, visible, enabled, editable, not covered) run
//! here, so a scenario costs one round trip and no JavaScript.
//!
//! A run whose current step cannot finish yet becomes a [`Waiter`]. Nothing
//! polls: a waiting step is tried again only when the page's DOM version moves
//! (or its document is replaced), a `goto` when its document reaches `load`,
//! and an action's settle when the page goes quiet.
//! `EngineHost::run_until_work` returns to the serve loop when a waiter is
//! ready, and `EngineHost::flush` drives the ready ones before sending queued
//! events.
//!
//! Settle: by default, actions (`act`, `mouse`, `keyboard`, `route`,
//! `viewport`, `media`) do NOT wait for full page settle (network idle,
//! 50 ms timers, rAF, ResizeObserver): they wait only for any document
//! navigation the action started (`work.navigations > 0`, up to the step's
//! timeout) plus one event-loop turn (queued tasks and owed `scroll` events).
//! Subsequent `check` and `act` steps already auto-wait on DOM changes.
//! Pass `settle: true` on a step (or on `Pyro.run`) for full page settle:
//! wait until the page is quiet (`Browser::page_work_since`: no queued task,
//! no `setTimeout` due within `TIMER_HORIZON`, no pending animation frame, no
//! navigation short of DOMContentLoaded, and no request in flight started
//! after the action began; owed `scroll` events and ResizeObservers run at
//! once via [`SETTLE_UPDATES`]), giving up after [`SETTLE_MAX`]. Pass
//! `settle: false` to skip even the navigation wait. An `idle` step
//! (`Pyro.idle`) always runs full settle for every request, up to its timeout.
//!
//! `release`: a held reply that goes straight to the page (not a request
//! released to the network) is delivered, and the page gets an event-loop
//! turn to act on it, before the next step starts ([`Phase::Deliver`]).
//!
//! Turns: each input event of a pointer action (`click`, `dblclick`, `hover`,
//! `drag`) is dispatched in its own task, with an event-loop turn (the frame
//! interval, then a marker task: queued tasks, due timers, animation frames)
//! between two of them, as Chromium delivers input events ([`Phase::Act`]). An
//! action that does not settle gets one such turn before the next step starts,
//! and so does an `eval` unless its script left the page nothing to run (it
//! only read: `Browser::work_stamp`). That turn runs the scroll steps the page
//! owes as well, so a step's own `scroll` event (a `focus` that revealed its
//! element) does not arrive a frame interval later, inside another step.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use pyro_browser::{Browser, NavigateOpts, PageId};
use pyro_dom::layout::Layout;
use pyro_dom::select::SelectorCache;
use pyro_dom::{Dom, NodeId, NodeKind, RoleId};
use pyro_js::JsException;
use pyro_runtime::{Scheduler, TaskSource};
use pyro_webapi::input::{self, MouseButton, MouseInput, MouseKind};
use pyro_webapi::PageDom;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{EngineHost, Queued};
use crate::msg::{self, CdpError, CdpResult};
use crate::target::{PageCommand, PageKey};

/// A step's timeout when neither it nor its run sets one. A step has no
/// upper bound: Playwright's "no limit" (its 0) arrives as a timeout longer
/// than any run (`NO_LIMIT` in the wright), and 0 means one try.
const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// Longest `delay` of a mocked response.
const MAX_DELAY_MS: u64 = 600_000;
/// Waiting runs per connection (each holds only its parsed steps).
const MAX_WAITERS: usize = 1024;
const MAX_STEPS: usize = 10_000;
/// Longest an action waits for the page to go quiet.
const SETTLE_MAX: Duration = Duration::from_millis(1_000);
/// Longest an action waits for active network requests started by the action.
const SETTLE_REQUEST_MAX: Duration = Duration::from_millis(5_000);
/// How many times a turn's marker task lets queued tasks go first.
const MARKER_HOPS: u32 = 4;

/// What a locator names. Exactly one of `css`, `xpath`, `testId`, `text`,
/// `role`, `label`, `placeholder` or `of` (another locator's matches, so a
/// filter or `nth` can follow an `nth`), searched inside each match of
/// `within` (else the document), joined with the matches of `or` (document
/// order) and kept only where every `and` matches too, narrowed by `filter`;
/// `nth` then picks one match instead of requiring a unique one.
#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Locator {
    css: Option<String>,
    xpath: Option<String>,
    of: Option<Box<Locator>>,
    test_id: Option<Pattern>,
    /// Attribute `testId` matches (default `data-testid`).
    test_id_attribute: Option<String>,
    text: Option<Pattern>,
    role: Option<String>,
    /// Accessible name for `role`.
    name: Option<Pattern>,
    /// `role` state filters (Playwright's `getByRole` options): `checked`
    /// and `pressed` (`true`, `false` or `"mixed"`), `disabled`, `expanded`,
    /// `selected`, `level`; `includeHidden` lets hidden elements match.
    #[serde(skip_serializing_if = "Option::is_none")]
    checked: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pressed: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expanded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    include_hidden: bool,
    label: Option<Pattern>,
    placeholder: Option<Pattern>,
    /// Playwright's `aria-ref=e5` selector: the element the document's last
    /// AI-mode ARIA snapshot gave this ref (`f1e5`: in the frame whose
    /// snapshot used the `f1` prefix).
    #[serde(skip_serializing_if = "Option::is_none")]
    aria_ref: Option<String>,
    /// Native `Runtime.RemoteObjectId` of an element handle (avoids DOM marker mutations).
    #[serde(skip_serializing_if = "Option::is_none")]
    object_id: Option<String>,
    /// Native `DOM.BackendNodeId` of an element.
    #[serde(skip_serializing_if = "Option::is_none")]
    backend_node_id: Option<i64>,
    /// Pre-resolved `(doc, node_id)` for `object_id` / `backend_node_id`, bound on command entry.
    #[serde(skip)]
    resolved_node: Option<(Weak<PageDom>, NodeId)>,
    /// Whole-string, case-sensitive match for text, name, label and
    /// placeholder (after whitespace normalization); otherwise a
    /// case-insensitive substring. A `{"regex"}` pattern ignores it.
    #[serde(default)]
    exact: bool,
    /// `text` follows Playwright's legacy `text="…"` selector engine rather
    /// than `getByText`: an exact string also matches an element one of whose
    /// own text-node runs equals it, and an element whose child matches too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    legacy_text: bool,
    within: Option<Box<Locator>>,
    filter: Option<Filter>,
    /// Index into the matches (negative counts from the end).
    nth: Option<i64>,
    /// Search inside the document of this `<iframe>` (a locator in the
    /// parent document; may itself have a `frame`).
    frame: Option<Box<Locator>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    or: Vec<Locator>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    and: Vec<Locator>,
}

impl Locator {
    // ---- role states ----

    fn has_role_states(&self) -> bool {
        self.checked.is_some()
            || self.pressed.is_some()
            || self.disabled.is_some()
            || self.expanded.is_some()
            || self.selected.is_some()
            || self.level.is_some()
    }

    /// Whether `n` (an element with the locator's role) has the asked states,
    /// using `disabled_memo` + `chain` to memoize `aria-disabled` ancestry when
    /// `self.disabled.is_some()`.
    fn role_states_hold(
        &self,
        dom: &Dom,
        n: NodeId,
        disabled_memo: &mut FxHashMap<NodeId, bool>,
        chain: &mut Vec<NodeId>,
        selected_cache: &mut pyro_dom::OptionSelectedCache,
    ) -> bool {
        let tri = |want: &Value, have: Option<&str>| match want {
            Value::Bool(true) => have == Some("true"),
            Value::Bool(false) => have != Some("true") && have != Some("mixed"),
            Value::String(s) => have == Some(s.as_str()),
            _ => false,
        };
        if let Some(want) = &self.checked {
            let have = match checked_state(dom, n, true) {
                Some(Checked::Yes) => "true",
                Some(Checked::Mixed) => "mixed",
                _ => "false",
            };
            if !tri(want, Some(have)) {
                return false;
            }
        }
        if let Some(want) = &self.pressed {
            if !tri(want, attr(dom, n, "aria-pressed")) {
                return false;
            }
        }
        if let Some(want) = self.disabled {
            let is_disabled = disabled(dom, n) || aria_disabled_true_memo(dom, n, disabled_memo, chain);
            if is_disabled != want {
                return false;
            }
        }
        if let Some(want) = self.expanded {
            if (attr(dom, n, "aria-expanded") == Some("true")) != want {
                return false;
            }
        }
        if let Some(want) = self.selected {
            let selected = attr(dom, n, "aria-selected") == Some("true")
                || (local(dom, n) == Some("option") && dom.option_selected_cached_id(n, selected_cache));
            if selected != want {
                return false;
            }
        }
        if let Some(want) = self.level {
            let level = attr(dom, n, "aria-level").and_then(|l| l.trim().parse::<u32>().ok()).or_else(|| {
                local(dom, n)
                    .and_then(|t| t.strip_prefix('h'))
                    .and_then(|d| d.parse::<u32>().ok())
                    .filter(|d| (1..=6).contains(d))
            });
            if level != Some(want) {
                return false;
            }
        }
        true
    }
}

/// Narrows a locator's matches. Every given condition must hold.
#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    visible: Option<bool>,
    /// Case-insensitive substring of the element's text.
    has_text: Option<Pattern>,
    has_not_text: Option<Pattern>,
    /// Matches at least one element inside.
    has: Option<Box<Locator>>,
    has_not: Option<Box<Locator>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Click,
    Fill,
    /// Focus the element as a script's `focus()` does
    /// ([`input::script_focus`]): its listeners run back to back, microtasks
    /// after them. `Fill`, `Press` and `Type` start with the same focus.
    Focus,
    Check,
    Uncheck,
    /// Focus, then a key press (`value`: a key name such as `Enter`, or a
    /// chord such as `Shift+Tab`).
    Press,
    /// Move the pointer to the element's center (tooltips, hover toolbars).
    Hover,
    /// Two clicks at the center, the second with click count 2.
    DblClick,
    /// Remove focus from the element as a script's `blur()` does
    /// ([`input::script_blur`]).
    Blur,
    /// Focus, then one key press per character of `value` (`pressSequentially`).
    Type,
    /// Set the files of an `<input type=file>` (`files`, or `value` as a path).
    Upload,
    DropFiles,
    /// Drag the element onto `to`: native drag and drop when the element is
    /// a drag source, else pointer moves with the button held.
    Drag,
    /// Move the pointer to the element's center, then a wheel turn of
    /// `deltaX`/`deltaY` there (scrolls the nearest scrollable container).
    Wheel,
}

impl Action {
    /// Actions that need an enabled element (Playwright's actionability:
    /// hover, focus, blur, wheel and drag do not; `press` and `type` focus
    /// the element and send the keys whatever its state).
    fn needs_enabled(self) -> bool {
        matches!(self, Action::Click | Action::DblClick | Action::Fill | Action::Check | Action::Uncheck)
    }
}

/// How a pointer action lands on its element.
#[derive(Clone, Copy, Debug)]
struct PointerOpts {
    /// `click`, `dblclick`, `mouse` down/up/click/dblclick (default left).
    button: MouseButton,
    /// Offset from the element's top-left instead of its center.
    position: Option<(f64, f64)>,
    /// Skip the hit test and the enabled check: act at the point whatever
    /// is there.
    force: bool,
    /// `wheel`: the delta.
    delta: (f64, f64),
    /// Modifier keys held during the action (`ctrlKey`, `shiftKey`, ... on its events).
    modifiers: input::Modifiers,
}

impl Default for PointerOpts {
    fn default() -> Self {
        PointerOpts {
            button: MouseButton::Left,
            position: None,
            force: false,
            delta: (0.0, 0.0),
            modifiers: input::Modifiers::default(),
        }
    }
}

/// `["Shift", "ControlOrMeta"]` as held modifiers (`ControlOrMeta` is Meta on macOS).
fn modifiers_of(names: &[String]) -> CdpResult<input::Modifiers> {
    let mut m = input::Modifiers::default();
    for name in names {
        match name.as_str() {
            "Shift" => m.shift = true,
            "Control" => m.ctrl = true,
            "Alt" => m.alt = true,
            "Meta" => m.meta = true,
            "ControlOrMeta" if cfg!(target_os = "macos") => m.meta = true,
            "ControlOrMeta" => m.ctrl = true,
            other => return Err(CdpError::invalid_params(format!("unknown modifier {other:?}"))),
        }
    }
    Ok(m)
}

/// A `mouse` step's action, at viewport coordinates (`page.mouse.*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseAction {
    Click,
    DblClick,
    Move,
    Down,
    Up,
    Wheel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Assert {
    Visible,
    Hidden,
    Text,
    ContainsText,
    Value,
    Count,
    Checked,
    /// A computed style property (`property`) equals `expected` (string or regex).
    Css,
    Attribute,
    Description,
    /// The element is the document's focused element.
    Focused,
    /// The accessible name equals `expected` (whitespace-normalized string or regex).
    Name,
    /// The element is not disabled (`expected: false` for disabled).
    Enabled,
    /// Exact `class` attribute match (string or regex).
    Class,
    /// Whitespace-separated class token containment.
    ContainsClass,
    /// Exact `id` attribute match (string or regex).
    Id,
    /// Computed ARIA role equals `expected`.
    Role,
    /// At least one element matches (`expected: false` for detached).
    Attached,
    /// Element is editable (`expected: false` for readonly).
    Editable,
    /// Form control has empty value, or element has whitespace-only textContent.
    Empty,
    /// Intersection ratio with viewport exceeds `expected` (default 0).
    InViewport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Count,
    Text,
    TextContent,
    InnerText,
    InnerHtml,
    Attribute,
    Checked,
    Editable,
    Value,
    Visible,
    Box,
    /// A computed style property (`property`).
    Css,
    /// The accessible name.
    Name,
    Focused,
    Enabled,
    /// The ARIA tree (aria_snapshot.rs), for `ariaSnapshot()`.
    Aria,
}

/// Which requests a `request` step looks for in the run's log.
#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequestMatch {
    /// Context scope includes prior runs of this same page, never sibling pages.
    scope: Option<RequestScope>,
    method: Option<String>,
    /// Exact path (no query).
    path: Option<String>,
    /// Substring of (or regex on) the full URL.
    url: Option<Pattern>,
    /// One status code or a list of acceptable ones (`200` or `[200, 304]`).
    status: Option<StatusSet>,
    /// Exactly this many finished matches (default: at least one).
    count: Option<usize>,
    /// Substring of (or regex on) the request body (as sent, UTF-8).
    body: Option<Pattern>,
    /// The request body, parsed as JSON, equals this value.
    body_json: Option<Value>,
    /// The request body is a JSON object with exactly these top-level keys.
    body_keys: Option<Vec<String>>,
    /// Request headers that must be present (names case-insensitive), each
    /// value a substring of (or regex on) the sent value.
    headers: Option<std::collections::BTreeMap<String, Pattern>>,
    /// Which requests count: `finished` (the default: finished or failed,
    /// as `status` needs) or `started` (sent, still in flight or done).
    state: Option<RequestState>,
    /// The result carries the matched response's body (`responseBody`, as
    /// text, or base64 with `responseBodyBase64`). The page's log keeps
    /// bodies from the run with the first such step on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    response_body: bool,
    /// The run's values get the matched response's body (with
    /// `responseBody`) or the matched request under this name.
    #[serde(default, rename = "as", skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum RequestScope {
    Batch,
    Context,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum RequestState {
    Started,
    Finished,
}

impl RequestMatch {
    /// Whether a logged request's method, URL, body and headers fit.
    fn accepts(&self, r: &super::network::LoggedRequest) -> bool {
        self.method.as_ref().is_none_or(|x| r.method.eq_ignore_ascii_case(x))
            && self.path.as_ref().is_none_or(|p| r.path() == p)
            && self.url.as_ref().is_none_or(|u| u.matches(&r.url, false))
            && self.body.as_ref().is_none_or(|p| r.post_data_text().is_some_and(|t| p.matches_raw(t)))
            && self.body_json.as_ref().is_none_or(|j| r.post_data_json().as_ref() == Some(j))
            && self.body_keys.as_ref().is_none_or(|keys| {
                r.post_data_json()
                    .as_ref()
                    .and_then(Value::as_object)
                    .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(k)))
            })
            && self
                .headers
                .as_ref()
                .is_none_or(|h| h.iter().all(|(name, p)| r.request_header_values(name).any(|v| p.matches_raw(v))))
    }
}

/// `status: 200` or `status: [200, 304]`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StatusSet(Vec<u16>);

impl StatusSet {
    fn accepts(&self, status: Option<u16>) -> bool {
        status.is_some_and(|s| self.0.contains(&s))
    }
}

impl<'de> Deserialize<'de> for StatusSet {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            One(u16),
            Many(Vec<u16>),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::One(s) => StatusSet(vec![s]),
            Raw::Many(v) if v.is_empty() => return Err(serde::de::Error::custom("status list is empty")),
            Raw::Many(v) => StatusSet(v),
        })
    }
}

impl Serialize for StatusSet {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0.as_slice() {
            [one] => one.serialize(s),
            many => many.serialize(s),
        }
    }
}

/// `{"mock": {...}}`: what the context answers matching requests with.
#[derive(Clone, Debug)]
struct MockSpec {
    url: Pattern,
    method: Option<String>,
    status: u16,
    content_type: Option<String>,
    default_type: &'static str,
    headers: Vec<(String, String)>,
    body: String,
    delay: Duration,
    abort: Option<String>,
    times: Option<u32>,
    /// Let the request reach the real backend (then `patch`, `hold`, `delay`
    /// apply to its response).
    passthrough: bool,
    /// Park the request (or its response) under this name until `release`.
    hold: Option<String>,
    /// `status`, `body` or `json` were given.
    responds: bool,
    patch: Option<PatchSpec>,
}

/// `mock.patch`: rewrites of a passed-through response. `json` is a JSON
/// merge patch (RFC 7396) when the real body is a JSON object, else the
/// new body; `body` replaces the body; `headers` are set.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PatchSpec {
    status: Option<u16>,
    #[serde(default)]
    headers: serde_json::Map<String, Value>,
    json: Option<Value>,
    body: Option<String>,
}

/// A file for `upload` (and `DOM.setFileInputFiles`).
#[derive(Clone, Debug)]
pub(super) struct UploadFile {
    name: String,
    mime: String,
    bytes: Vec<u8>,
    /// `File.lastModified` (ms since the epoch); `None`: now.
    last_modified: Option<f64>,
}

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

/// The file at `path`, at most [`MAX_UPLOAD_BYTES`], named by its last
/// component, typed by its extension and dated by its modification time.
pub(super) fn read_upload_path(path: &str) -> CdpResult<UploadFile> {
    let meta = std::fs::metadata(path).map_err(|e| CdpError::invalid_params(format!("upload {path}: {e}")))?;
    if meta.len() as usize > MAX_UPLOAD_BYTES {
        return Err(CdpError::invalid_params(format!("upload {path}: file is too large")));
    }
    let bytes = std::fs::read(path).map_err(|e| CdpError::invalid_params(format!("upload {path}: {e}")))?;
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mime = mime_of(&name);
    let last_modified =
        meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64);
    Ok(UploadFile { name, mime, bytes, last_modified })
}

/// Why `id` cannot take files, if it cannot: not an `<input type=file>`.
pub(super) fn not_a_file_input(page: &PageDom, id: NodeId) -> Option<&'static str> {
    let dom = page.dom.borrow();
    let is_file_input =
        local(&dom, id) == Some("input") && attr(&dom, id, "type").is_some_and(|t| t.eq_ignore_ascii_case("file"));
    (!is_file_input).then_some("element is not an <input type=file>")
}

/// Gives the file input `id` `files`, then fires `input` and `change`.
pub(super) fn set_file_input(page: &Rc<PageDom>, id: NodeId, files: &[UploadFile]) -> Result<(), String> {
    let now = now_ms();
    let entries: Vec<pyro_webapi::file::FileEntry> = files
        .iter()
        .map(|f| pyro_webapi::file::FileEntry {
            name: f.name.clone(),
            mime: f.mime.clone(),
            bytes: bytes::Bytes::from(f.bytes.clone()),
            last_modified: f.last_modified.unwrap_or(now),
        })
        .collect();
    page.set_input_files(id, entries).map_err(|e| format!("{e:?}"))?;
    input::fire_simple(page, id, "input", true, false);
    input::fire_user_change(page, id);
    Ok(())
}

/// What an action step waits for after it finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settle {
    /// Explicit `settle: false` (`noWaitAfter: true`): one event-loop turn
    /// only; skips even waiting for a navigation the action started.
    None,
    /// Default (`settle` omitted): waits for any document navigation the
    /// action started (`work.navigations > 0`, up to the step's timeout),
    /// plus one event-loop turn (queued tasks and owed `scroll` events).
    Navigation,
    /// Explicit `settle: true` (on the step or run): full page settle
    /// (`Browser::page_work_since`), up to [`SETTLE_MAX`] (or `step_deadline`
    /// while navigating).
    Full,
}

impl Settle {
    fn resolve(step: Option<bool>, default: Settle) -> Settle {
        match step {
            Some(true) => Settle::Full,
            Some(false) => Settle::None,
            None => default,
        }
    }
}

/// A run holds a few steps; the large `Act` variant is not worth boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
enum Step {
    /// Waits for the current document's `load` (a prepared page taken while
    /// it was still booting).
    Loaded { dom_ready: bool },
    /// Reloads the current document and waits for its `load`.
    Reload,
    /// Waits until the page URL contains (or matches) the pattern.
    Url(Pattern),
    /// Registers a network mock on the page's browser context.
    Mock(MockSpec),
    /// Removes mocks by URL pattern (all when `None`).
    Unmock(Option<Pattern>),
    /// Releases the requests (or responses) a mock holds under this name;
    /// waits for one to be held.
    Release {
        hold: String,
        body: Option<String>,
    },
    Held {
        hold: String,
        count: usize,
        key: Option<String>,
        status: StatusSet,
    },
    AdvanceTime {
        ms: u64,
    },
    /// Waits for the next download the page starts (since the run began).
    Download {
        /// Directory to save it in (as the suggested name).
        save_to: Option<String>,
        key: Option<String>,
    },
    /// Waits for the next popup this page opened; its target id.
    Popup {
        key: Option<String>,
    },
    DownloadCount {
        key: Option<String>,
    },
    Goto {
        url: String,
        dom_ready: bool,
    },
    /// Waits until the page is quiet (see the module docs), up to the step's
    /// timeout; never fails, reports what was still pending instead.
    Idle,
    /// Same-document navigation: `history.pushState` and a `popstate` event,
    /// as a client-side router reacts to.
    Route {
        url: String,
        settle: Settle,
    },
    Eval {
        expression: String,
        key: Option<String>,
        /// Call the expression's function value instead of returning it.
        call: Option<Box<EvalCall>>,
    },
    /// Resizes the viewport mid-run (`innerWidth`, `resize`, media queries,
    /// layout).
    Viewport {
        width: u32,
        height: u32,
        settle: Settle,
    },
    /// Replaces the page's media emulation (`prefers-color-scheme`, ...).
    Media {
        emulation: super::metrics::MediaEmulation,
        settle: Settle,
    },
    /// The following steps drive another page of the context: a popup's
    /// `as` key, a target id, or `main` (the page the run started on).
    Page {
        target: String,
    },
    Request(RequestMatch),
    Act {
        locator: Locator,
        action: Action,
        value: String,
        settle: Settle,
        /// `drag`: the drop target.
        to: Option<Locator>,
        /// `upload`: the files.
        files: Vec<UploadFile>,
        /// `click`, `dblclick`, `hover`, `wheel`: how the pointer lands.
        pointer: PointerOpts,
    },
    /// A pointer action at viewport coordinates, not tied to an element.
    Mouse {
        action: MouseAction,
        /// Where; `down`, `up` and `wheel` default to the current position.
        x: Option<f64>,
        y: Option<f64>,
        pointer: PointerOpts,
        /// `move`: intermediate moves from the current position.
        steps: u32,
        settle: Settle,
    },
    /// Keys sent to the focused element (the body when none has focus), as
    /// Playwright's `page.keyboard.press` / `keyboard.type`.
    Keyboard {
        /// A key or chord (`Escape`, `Shift+Tab`) for `press`.
        press: Option<String>,
        /// Text typed one key press per character.
        text: Option<String>,
        modifiers: input::Modifiers,
        settle: Settle,
    },
    Check {
        locator: Locator,
        assert: Assert,
        expected: Value,
        not: bool,
        /// `css` / `attribute`: the property or attribute name.
        property: Option<String>,
        ignore_case: bool,
        use_inner_text: bool,
    },
    Read {
        locator: Locator,
        read: Read,
        key: Option<String>,
        /// `css` / `attribute`: the property or attribute name.
        property: Option<String>,
        /// Return an array over all matching elements without waiting.
        all: bool,
        /// `aria` in AI mode: frame seqs by frame id (`QueryParams`).
        ai: Option<Box<std::collections::HashMap<String, u32>>>,
        /// `aria` in agent mode: direct `agent-browser` snapshot formatting.
        agent: Option<Box<super::aria_snapshot::AgentSnapshotOptions>>,
    },
    /// Renders the page (or an area, or an element) and compares it with a
    /// baseline image (`screenshot.rs`).
    MatchScreenshot(Box<ShotStep>),
}

/// A `matchScreenshot` step.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "render"), allow(dead_code))]
pub(super) struct ShotStep {
    pub(super) name: String,
    /// PNG bytes; omitted: the baseline cached under `name` on this
    /// connection, else the render is returned (`recorded`).
    pub(super) baseline: Option<Vec<u8>>,
    /// Display-list hash stored with the baseline.
    pub(super) scene_hash: Option<u64>,
    /// 0..1: per-channel difference a pixel may have and still match.
    pub(super) threshold: f64,
    pub(super) max_diff_pixels: Option<u64>,
    pub(super) max_diff_pixel_ratio: Option<f64>,
    /// CSS px, relative to the document.
    pub(super) clip: Option<(f64, f64, f64, f64)>,
    pub(super) full_page: bool,
    /// Capture this element's box.
    pub(super) locator: Option<Locator>,
    /// Ignore the baseline: render and return the image.
    pub(super) update: bool,
    pub(super) capture_only: bool,
    pub(super) key: Option<String>,
    /// Animations as Playwright's `animations: "disabled"` leaves them (see
    /// `PageDom::settled_animation_frame`), else where they are.
    pub(super) settle_animations: bool,
}

impl Step {
    /// Fixed enum labels only: never serialize a selector, URL or payload.
    fn trace_kind(&self) -> &'static str {
        match self {
            Step::Loaded { .. } => "loaded",
            Step::Reload => "reload",
            Step::Url(_) => "url",
            Step::Mock(_) => "mock",
            Step::Unmock(_) => "unmock",
            Step::Release { .. } => "release",
            Step::Held { .. } => "held",
            Step::AdvanceTime { .. } => "advanceTime",
            Step::Download { .. } => "download",
            Step::Popup { .. } => "popup",
            Step::DownloadCount { .. } => "downloadCount",
            Step::Goto { .. } => "goto",
            Step::Idle => "idle",
            Step::Route { .. } => "route",
            Step::Eval { .. } => "eval",
            Step::Viewport { .. } => "viewport",
            Step::Media { .. } => "media",
            Step::Page { .. } => "page",
            Step::Request(_) => "request",
            Step::Act { .. } => "act",
            Step::Mouse { .. } => "mouse",
            Step::Keyboard { .. } => "keyboard",
            Step::Check { .. } => "check",
            Step::Read { .. } => "read",
            Step::MatchScreenshot(_) => "matchScreenshot",
        }
    }

    fn describe(&self) -> String {
        match self {
            Step::Goto { url, .. } => format!("goto {url}"),
            Step::Loaded { .. } => "loaded".into(),
            Step::Idle => "idle".into(),
            Step::Reload => "reload".into(),
            Step::Url(p) => format!("url {}", p.text),
            Step::Mock(m) => format!("mock {}", m.url.text),
            Step::Unmock(Some(p)) => format!("unmock {}", p.text),
            Step::Unmock(None) => "unmock".into(),
            Step::Release { hold, .. } => format!("release {hold}"),
            Step::Held { hold, .. } => format!("held response {hold}"),
            Step::AdvanceTime { ms } => format!("advanceTime {ms}"),
            Step::Download { .. } => "download".into(),
            Step::DownloadCount { .. } => "downloadCount".into(),
            Step::Popup { .. } => "popup".into(),
            Step::Route { url, .. } => format!("route {url}"),
            Step::Eval { .. } => "eval".into(),
            Step::Viewport { width, height, .. } => format!("viewport {width}x{height}"),
            Step::Media { emulation, .. } => format!("media {emulation:?}"),
            Step::Page { target } => format!("page {target}"),
            Step::Request(m) => {
                let mut value = serde_json::to_value(m).map(prune).unwrap_or_default();
                if let Some(headers) = value.get_mut("headers") {
                    *headers = super::network::redact_header_values(headers.take());
                }
                format!("request {value}")
            }
            Step::Act { locator, action, .. } => format!("{action:?} {}", locator.describe()),
            Step::Mouse { action, x, y, .. } => match (x, y) {
                (Some(x), Some(y)) => format!("mouse {action:?} at {x},{y}"),
                _ => format!("mouse {action:?}"),
            },
            Step::Keyboard { press: Some(key), .. } => format!("keyboard press {key}"),
            Step::Keyboard { .. } => "keyboard type".into(),
            Step::Check { locator, assert, .. } => format!("expect {assert:?} {}", locator.describe()),
            Step::Read { locator, read, .. } => format!("read {read:?} {}", locator.describe()),
            Step::MatchScreenshot(shot) => format!("matchScreenshot {}", shot.name),
        }
    }
}

/// A step result or `Pyro.run` reply serialized directly without intermediate
/// `serde_json::Value` tree construction when the engine already produced JSON text.
#[derive(Clone, Serialize)]
#[serde(untagged)]
enum StepJson {
    Value(Value),
    Raw(Box<serde_json::value::RawValue>),
    Reply(Box<RunReply>),
}

#[derive(Clone, Serialize)]
struct RunReply {
    results: Vec<StepJson>,
    reads: std::collections::BTreeMap<String, StepJson>,
    requests: Vec<Value>,
    ms: f64,
}

/// One try of a step.
enum Attempt {
    Done(Value),
    DoneRaw(Box<serde_json::value::RawValue>),
    /// Not yet: the reason is reported if the deadline passes.
    Retry(String),
    /// A focus handler replaced or redirected the target; reacquire after an event-loop turn.
    RetrySoon(String),
    /// The action's first input event went out; the rest follow, one per
    /// event-loop turn.
    Continue(Box<Sequence>),
}

/// Diagnostic only. No Drop record: cancellation must leave the last
/// started step unmatched rather than falsely marking it complete.
struct RunStepTrace {
    process_id: u32,
    active: Cell<Option<usize>>,
    attempts_started: Cell<u64>,
    attempts_completed: Cell<u64>,
    attempt_ms: Cell<f64>,
    post_eval_turn: Cell<Option<Instant>>,
    waits: WaitTrace,
}

/// Where a step's time went (`pyro-run-wait`, one record per step): the time
/// the driver itself ran (`drive`), and the time the run was parked, by the
/// phase it waited in and what the page still had to do then (`settle
/// requests`: settling, a request in flight). Sampled between loop tasks, so
/// each interval is one task, or one sleep of the loop. Wall and thread CPU
/// time per bucket: CPU far below wall is a loop that slept (or a machine
/// with no CPU to give).
#[derive(Default)]
struct WaitTrace {
    /// The interval running now: its bucket, start, and the thread's CPU time then.
    open: Cell<Option<(WaitBucket, Instant, Duration)>>,
    /// Per bucket: intervals, wall time, CPU time.
    buckets: RefCell<Vec<(WaitBucket, u64, Duration, Duration)>>,
    /// The thread's CPU time when the step started.
    step: Cell<Option<Duration>>,
}

/// (phase, what the page had pending).
type WaitBucket = (&'static str, &'static str);

impl WaitTrace {
    /// Ends the interval running now and starts one in `next`.
    fn mark(&self, next: Option<WaitBucket>, now: Instant) {
        let cpu = crate::fork_stats::thread_cpu();
        if let Some((bucket, since, cpu_then)) = self.open.take() {
            let wall = now.saturating_duration_since(since);
            let used = cpu.saturating_sub(cpu_then);
            let mut buckets = self.buckets.borrow_mut();
            match buckets.iter_mut().find(|(b, ..)| *b == bucket) {
                Some((_, n, w, c)) => {
                    *n += 1;
                    *w += wall;
                    *c += used;
                }
                None => buckets.push((bucket, 1, wall, used)),
            }
        }
        self.open.set(next.map(|bucket| (bucket, now, cpu)));
    }

    fn start_step(&self, now: Instant) {
        self.open.set(None);
        self.buckets.borrow_mut().clear();
        self.step.set(Some(crate::fork_stats::thread_cpu()));
        self.mark(Some(("drive", "")), now);
    }

    /// The step's record fields; the driver keeps running in `drive`.
    fn finish_step(&self, record: &mut Value) {
        let now = Instant::now();
        self.mark(Some(("drive", "")), now);
        let ms = |d: Duration| (d.as_secs_f64() * 1e6).round() / 1e3;
        let mut waits = serde_json::Map::new();
        for (bucket, n, wall, cpu) in self.buckets.borrow_mut().drain(..) {
            let name = if bucket.1.is_empty() { bucket.0.to_owned() } else { format!("{} {}", bucket.0, bucket.1) };
            waits.insert(name, json!([n, ms(wall), ms(cpu)]));
        }
        record["waits"] = Value::Object(waits);
        if let Some(cpu) = self.step.take() {
            record["cpuMs"] = json!(ms(crate::fork_stats::thread_cpu().saturating_sub(cpu)));
        }
    }
}

/// What holds a page's work up, most immediate first (a queued task runs
/// before the loop sleeps on a request or a timer).
fn waiting_on(work: Option<pyro_browser::PageWork>) -> &'static str {
    match work {
        None => "gone",
        Some(w) if w.tasks > 0 => "tasks",
        Some(w) if w.navigations > 0 => "navigation",
        Some(w) if w.requests > 0 => "requests",
        Some(w) if w.scrolls > 0 => "scrolls",
        Some(w) if w.observers > 0 => "observers",
        Some(w) if w.frames > 0 => "frames",
        Some(w) if w.timers > 0 => "timers",
        Some(_) => "idle",
    }
}

impl RunStepTrace {
    fn emit(&self, job: &Job, kind: &'static str, event: &'static str) {
        use std::io::Write;
        let line = format!(
            "pyro-run-step {}\n",
            json!({
                "pid": self.process_id,
                "runId": job.id,
                "step": job.index,
                "kind": kind,
                "event": event,
                "elapsedMs": job.started.elapsed().as_secs_f64() * 1e3,
            })
        );
        // An unavailable diagnostic sink must not fail the browser action.
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }
}

// Detailed records are bounded independently of retries. A terminal summary
// still reports every completed attempt; cancellation never fabricates one.
const TRACE_ATTEMPT_LIMIT: u64 = 8;

#[derive(Clone, Copy)]
struct RunStageContext {
    process_id: u32,
    run_id: u64,
    step: usize,
    started: Instant,
}

impl RunStageContext {
    fn record(self, stage: &'static str, event: &'static str) -> Value {
        json!({ "pid": self.process_id, "runId": self.run_id, "step": self.step,
            "stage": stage, "event": event, "elapsedMs": self.started.elapsed().as_secs_f64() * 1e3 })
    }

    fn span(self, stage: &'static str) -> RunStageSpan {
        emit_run_stage(self.record(stage, "start"));
        RunStageSpan { context: self, stage, started: Instant::now(), finished: false }
    }
}

fn emit_run_stage(record: Value) {
    use std::io::Write;
    let line = format!("pyro-run-stage {}\n", record);
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

struct RunStageSpan {
    context: RunStageContext,
    stage: &'static str,
    started: Instant,
    finished: bool,
}
impl RunStageSpan {
    fn finish(mut self, outcome: &'static str) {
        self.finished = true;
        self.emit("end", outcome);
    }
    fn emit(&self, event: &'static str, outcome: &'static str) {
        let mut record = self.context.record(self.stage, event);
        record["durationMs"] = json!(self.started.elapsed().as_secs_f64() * 1e3);
        record["outcome"] = json!(outcome);
        emit_run_stage(record);
    }
}
impl Drop for RunStageSpan {
    fn drop(&mut self) {
        if !self.finished {
            self.emit("error", "error");
        }
    }
}

struct RunAttemptSpan<'a> {
    trace: &'a RunStepTrace,
    context: RunStageContext,
    stage: &'static str,
    number: u64,
    started: Instant,
}
impl RunAttemptSpan<'_> {
    fn finish(self, attempt: Option<&Attempt>) {
        let ms = self.started.elapsed().as_secs_f64() * 1e3;
        self.trace.attempts_completed.set(self.trace.attempts_completed.get() + 1);
        self.trace.attempt_ms.set(self.trace.attempt_ms.get() + ms);
        if self.number <= TRACE_ATTEMPT_LIMIT {
            let outcome = match attempt {
                Some(Attempt::Done(_) | Attempt::DoneRaw(_)) => "done",
                Some(Attempt::Retry(_)) => "retry",
                Some(Attempt::RetrySoon(_)) => "retrySoon",
                Some(Attempt::Continue(_)) => "continue",
                None => "error",
            };
            let mut record = self.context.record(self.stage, if attempt.is_some() { "end" } else { "error" });
            record["attempt"] = json!(self.number);
            record["durationMs"] = json!(ms);
            record["outcome"] = json!(outcome);
            emit_run_stage(record);
        }
    }
}

/// A command's steps and what they produced so far.
struct Job {
    id: u64,
    session: String,
    page: PageKey,
    pid: PageId,
    steps: Vec<(Rc<Step>, Duration)>,
    index: usize,
    results: Vec<StepJson>,
    reads: std::collections::BTreeMap<String, StepJson>,
    /// `Pyro.act` / `Pyro.expect`: reply with the step's own result.
    single: bool,
    started: Instant,
    trace: Option<RunStepTrace>,
    /// Request log sequence when the run started (`Pyro.run` only).
    log_from: Option<usize>,
    /// Downloads and popups recorded before the run started are not its.
    downloads_from: usize,
    popups_from: usize,
    /// The page the run started on (`page: "main"`, the reply's requests).
    home: PageKey,
    /// Where the run left the other pages it drove (`page` steps).
    parked: Vec<PageCursor>,
}

/// A page's run state while a `page` step drives another one.
struct PageCursor {
    page: PageKey,
    pid: PageId,
    log_from: Option<usize>,
    downloads_from: usize,
}

impl Job {
    fn trace_step_start(&self) {
        let (Some(trace), Some((step, _))) = (&self.trace, self.steps.get(self.index)) else { return };
        if trace.active.get() == Some(self.index) {
            return;
        }
        trace.active.set(Some(self.index));
        trace.attempts_started.set(0);
        trace.attempts_completed.set(0);
        trace.attempt_ms.set(0.0);
        trace.post_eval_turn.set(None);
        trace.waits.start_step(Instant::now());
        trace.emit(self, step.trace_kind(), "start");
    }

    /// The driver runs this job's step from `now` on (it was parked).
    fn trace_driving(&self, now: Instant) {
        if let Some(trace) = &self.trace {
            trace.waits.mark(Some(("drive", "")), now);
        }
    }

    /// A settle ended: how long it took and what was still pending.
    fn trace_settle(&self, ms: f64, pending: Option<&pyro_browser::PageWork>) {
        if let Some(context) = self.trace_stage_context() {
            let mut record = context.record("settle", "end");
            record["durationMs"] = json!(ms);
            record["outcome"] = json!(if pending.is_some() { "gaveUp" } else { "quiet" });
            if let Some(work) = pending {
                record["pending"] = pending_json(work);
            }
            emit_run_stage(record);
        }
    }

    fn trace_stage_context(&self) -> Option<RunStageContext> {
        self.trace.as_ref().map(|trace| RunStageContext {
            process_id: trace.process_id,
            run_id: self.id,
            step: self.index,
            started: self.started,
        })
    }

    fn trace_attempt(&self, stage: &'static str) -> Option<RunAttemptSpan<'_>> {
        let trace = self.trace.as_ref()?;
        let context = self.trace_stage_context()?;
        let number = trace.attempts_started.get() + 1;
        trace.attempts_started.set(number);
        if number <= TRACE_ATTEMPT_LIMIT {
            let mut record = context.record(stage, "start");
            record["attempt"] = json!(number);
            emit_run_stage(record);
        } else if number == TRACE_ATTEMPT_LIMIT + 1 {
            let mut record = context.record(stage, "truncated");
            record["completedAttempts"] = json!(trace.attempts_completed.get());
            record["attemptMs"] = json!(trace.attempt_ms.get());
            emit_run_stage(record);
        }
        Some(RunAttemptSpan { trace, context, stage, number, started: Instant::now() })
    }

    fn trace_post_eval_turn_start(&self) {
        if let (Some(trace), Some(context)) = (&self.trace, self.trace_stage_context()) {
            emit_run_stage(context.record("post_eval_turn", "start"));
            trace.post_eval_turn.set(Some(Instant::now()));
        }
    }

    /// An `eval` that left the page nothing to run goes on without a turn.
    fn trace_post_eval_turn_skipped(&self) {
        if let Some(context) = self.trace_stage_context() {
            emit_run_stage(context.record("post_eval_turn", "skipped"));
        }
    }

    fn trace_post_eval_turn_finish(&self, event: &'static str) {
        if let (Some(trace), Some(context)) = (&self.trace, self.trace_stage_context()) {
            if let Some(started) = trace.post_eval_turn.take() {
                let mut record = context.record("post_eval_turn", event);
                record["durationMs"] = json!(started.elapsed().as_secs_f64() * 1e3);
                record["outcome"] = json!(if event == "error" { "error" } else { "done" });
                emit_run_stage(record);
            }
        }
    }

    fn trace_step_end(&self) {
        self.trace_step_finish("end");
    }

    fn trace_step_error(&self) {
        self.trace_step_finish("error");
    }

    fn trace_step_finish(&self, event: &'static str) {
        let (Some(trace), Some((step, _))) = (&self.trace, self.steps.get(self.index)) else { return };
        if trace.active.take() == Some(self.index) {
            self.trace_post_eval_turn_finish(event);
            if trace.attempts_started.get() > 0 {
                let stage = if matches!(step.as_ref(), Step::Request(_)) { "request_attempt" } else { "check_attempt" };
                let mut record = self.trace_stage_context().expect("trace present").record(stage, "summary");
                record["startedAttempts"] = json!(trace.attempts_started.get());
                record["completedAttempts"] = json!(trace.attempts_completed.get());
                record["attemptMs"] = json!(trace.attempt_ms.get());
                record["recordedAttempts"] = json!(trace.attempts_started.get().min(TRACE_ATTEMPT_LIMIT));
                record["truncated"] = json!(trace.attempts_started.get() > TRACE_ATTEMPT_LIMIT);
                emit_run_stage(record);
            }
            let mut record = json!({ "pid": trace.process_id, "runId": self.id, "step": self.index,
                "kind": step.trace_kind(), "event": event });
            trace.waits.finish_step(&mut record);
            {
                use std::io::Write;
                let _ = std::io::stderr().lock().write_all(format!("pyro-run-wait {record}\n").as_bytes());
            }
            trace.emit(self, step.trace_kind(), event);
        }
    }

    fn reply(mut self, requests: Vec<Value>) -> StepJson {
        if self.single {
            return self.results.pop().unwrap_or_else(|| StepJson::Value(json!({})));
        }
        StepJson::Reply(Box::new(RunReply {
            results: self.results,
            reads: self.reads,
            requests,
            ms: self.started.elapsed().as_secs_f64() * 1e3,
        }))
    }

    fn fail(&self, error: CdpError) -> CdpError {
        self.trace_step_error();
        if self.single {
            return error;
        }
        let what = self.steps.get(self.index).map(|(s, _)| s.describe()).unwrap_or_default();
        let data = error.data;
        CdpError::server(format!("step {} ({what}): {}", self.index, error.message)).with_data(data)
    }
}

/// Where the current step is.
enum Phase {
    /// Tried; tried again when the document changes.
    Try,
    /// `goto` started; waits for the new document's `load` (or DOMContentLoaded).
    /// `navigation`: the step navigated (`goto`, `reload`), which fails when
    /// it commits an error document; a `loaded` step waits for any document.
    Load { loader: String, dom_ready: bool, navigation: bool },
    /// The step's action ran (or an `idle` step started); waits until the
    /// page is quiet, counting the requests started after the mark `after`
    /// (`Browser::request_mark`, taken before the action; 0 for all of them).
    /// `updates`: how many more times it may run the page's rendering update
    /// ahead of the frame interval ([`SETTLE_UPDATES`]).
    Settle { after: u64, since: Instant, until: Instant, updates: u8, navigating: bool, requests: bool },
    /// An action started a document navigation (`work.navigations > 0`) under
    /// [`Settle::Navigation`]; waits only for `work.navigations == 0` (up to
    /// `step_deadline`), without waiting for fetch/XHR, timers, rAF, or RO.
    Navigate,
    /// `release` let held replies go straight to the page (`requests`);
    /// waits until they are delivered, at most until `until`. The page then
    /// gets a turn to act on them.
    Deliver { requests: Vec<pyro_net::RequestId>, until: Instant },
    /// `eval` returned a promise; waits for it to settle.
    Await(Settlement),
    /// A `matchScreenshot` render runs on the render thread.
    Render(RenderSettlement),
    /// An action's input events still to dispatch (`seq`), one per
    /// event-loop turn; with none left, the turn after a non-settling step.
    /// A turn: the frame interval passes (`at`), then a marker task posted
    /// behind the tasks and timers due by then (`hop`) runs. `before`: the
    /// request mark taken before the action, when it settles. `check_nav`:
    /// when the post-step turn finishes, wait for any navigation it started.
    Act { seq: Option<Box<Sequence>>, before: Option<u64>, hop: Option<Rc<Cell<bool>>>, at: Instant, check_nav: bool },
}

/// Where a promise an `eval` step returned lands once it settles: its JSON
/// value, or the rejection's message.
type Settlement = Rc<RefCell<Option<Result<StepJson, String>>>>;

/// Where a `matchScreenshot` step's outcome lands: its result, or the
/// failure (a mismatch carries the images in `data`).
pub(super) type RenderSettlement = Rc<RefCell<Option<Result<Value, CdpError>>>>;

/// What evaluating an `eval` step produced.
enum Evaluated {
    Value(StepJson),
    /// A thenable: its settlement arrives later.
    Pending(Settlement),
}

/// An event-loop turn lasts at least this long: the loop goes idle in it,
/// so an animation frame the event's handlers requested runs in it (frames
/// run as soon as the loop is idle while a client acts,
/// `pyro_browser::note_client_activity`).
const TURN: Duration = Duration::from_millis(1);

/// How many times one settle runs the page's rendering update at once when
/// that is all the page still waits for (`Browser::update_rendering`): its
/// queued `scroll` events fire and its ResizeObservers gather. Both are paced
/// (16 ms or more apart) so that a busy page does not lay out after every
/// task; a page with nothing else to do would only sleep the interval out,
/// once per round of handlers that scroll or resize something again. Past
/// this many rounds (observers that keep resizing each other, a scroll
/// handler that keeps scrolling) the pacing applies again.
const SETTLE_UPDATES: u8 = 4;

/// Where a mouse event of a [`Sequence`] goes.
#[derive(Clone, Copy)]
enum At {
    /// The located element's center, computed when the event is dispatched
    /// (hover-dependent layout can shift it between events); once the element
    /// left the document, the last point.
    Element,
    /// The last point.
    Here,
    /// A press's release: the last point while the pressed element is still
    /// under it. When page work that ran between the press and the release
    /// (a list above it finished loading) moved the element away, the
    /// element's new center instead, so the click stays on what was pressed;
    /// when something now covers it, the last point.
    Release,
    Point(f64, f64),
}

/// One input event of an action.
#[derive(Clone, Copy)]
enum Input {
    Mouse { kind: MouseKind, button: MouseButton, buttons: u16, count: u32, at: At },
    Drag { kind: input::DragKind, x: f64, y: f64 },
}

/// A `drag`'s target, geometry and, once a move started a native drag, its data.
struct DragSeq {
    to: NodeId,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    native: Option<input::DragData>,
}

fn window_handles_issued(page: &PageDom) -> Option<u32> {
    let realm = page.main_world_realm()?;
    let scope = realm.scope().ok()?;
    Some(scope.global_data::<pyro_browser::Window>()?.handles_issued())
}

#[derive(Default)]
struct PointerStability {
    frame: Option<Rc<Cell<bool>>>,
    /// The box at the last frame that saw it change, and when.
    previous: Option<(pyro_dom::layout::Rect, Instant)>,
    ready: bool,
    /// How long the box must stay the same: [`STABLE_SPAN`] before the first
    /// move, nothing beyond two frames alike before the press after it.
    span: Duration,
    /// `window_handles_issued` captured when requesting `frame`: if unchanged
    /// when the frame completes with identical bounds, no active rAF loop ran.
    handles_before_frame: Option<u32>,
    /// Set when `Moved` is dispatched while `ready` is true: holds
    /// `(dom.version(), layout.scroll_generation(), window_handles_issued)`
    /// captured before `Moved` so `Pressed` can skip re-stabilizing when no
    /// DOM/style change, scroll, timer/rAF, pending work, animation, or box
    /// shift occurred.
    verify_after_move: Option<(u64, u64, Option<u32>)>,
}

struct CachedTarget {
    point: (f64, f64),
    dom_version: u64,
    scroll_gen: u64,
    viewport: (u32, u32),
}

impl CachedTarget {
    fn capture(page: &PageDom, point: (f64, f64)) -> Option<Self> {
        if page.moving_animation_frame_interval().is_some() {
            return None;
        }
        let dom_version = page.dom.borrow().version();
        let layout = page.layout();
        Some(Self {
            point,
            dom_version,
            scroll_gen: layout.scroll_generation(),
            viewport: (layout.inner_width(), layout.inner_height()),
        })
    }

    fn matches(&self, page: &PageDom) -> bool {
        if page.moving_animation_frame_interval().is_some() {
            return false;
        }
        if page.dom.borrow().version() != self.dom_version {
            return false;
        }
        let layout = page.layout();
        layout.scroll_generation() == self.scroll_gen
            && (layout.inner_width(), layout.inner_height()) == self.viewport
    }
}

impl PointerStability {
    /// Before the first move: Playwright waits for a box that is the same in
    /// two consecutive rendering frames (about 16 ms apart). Frames run back
    /// to back here while a client drives the page, so a box counts as stable
    /// only once it stayed put for a frame's time: a sheet sliding in is
    /// hovered and clicked where it stops, not on its way.
    fn before_move() -> PointerStability {
        PointerStability { span: STABLE_SPAN, ..Default::default() }
    }

    /// Provably stationary element on a quiet page (no moving CSS animations,
    /// no smooth scroll, no pending work, and no active rAF/timer loop): ready
    /// to dispatch `Moved` immediately without waiting for extra frames.
    fn already_stable(bounds: pyro_dom::layout::Rect) -> PointerStability {
        PointerStability {
            previous: Some((bounds, Instant::now())),
            ready: true,
            ..Default::default()
        }
    }
}

/// See [`PointerStability::before_move`].
const STABLE_SPAN: Duration = Duration::from_millis(16);

/// The input events of an action still to dispatch, each in its own task so
/// that, as in Chromium, the tasks, timers and animation frames one event's
/// handlers queued run before the next event (a React commit that swaps in a
/// control on hover lands before the press; dnd-kit's frame between moves).
pub(super) struct Sequence {
    page: Rc<PageDom>,
    /// The located element. When it leaves the document mid-sequence, the
    /// rest goes to the element under the pointer, as Chromium's does.
    id: NodeId,
    opts: PointerOpts,
    m: MouseInput,
    events: std::collections::VecDeque<Input>,
    drag: Option<DragSeq>,
    stability: Option<PointerStability>,
    cached_target: Option<CachedTarget>,
    /// The ResizeObserver deliveries counted when the press first waited on
    /// resize work.
    resize_round: Option<u64>,
}

impl Sequence {
    fn new(
        page: &Rc<PageDom>,
        id: NodeId,
        opts: PointerOpts,
        m: MouseInput,
        events: impl IntoIterator<Item = Input>,
    ) -> Sequence {
        Sequence {
            page: page.clone(),
            id,
            opts,
            m,
            events: events.into_iter().collect(),
            drag: None,
            stability: None,
            cached_target: None,
            resize_round: None,
        }
    }

    /// Dispatches the next event. `Ok(None)`: more follow; `Ok(Some)`: the
    /// action's result. `Err`: why the step must be tried again.
    fn advance(&mut self, page_quiet: bool, quiet_handles: &mut Option<(Weak<PageDom>, u32)>) -> Result<Option<Value>, String> {
        let page = self.page.clone();
        if page.is_disposed() {
            return Err("document is gone".into());
        }
        // The sizes the current layout changed are delivered before the
        // press, as Chromium's rendering update does before input reaches
        // the page. One delivered round settles them: observers that resize
        // something again in every round (Chromium delivers once per frame
        // and never holds input for them) do not hold the press.
        if !self.opts.force
            && matches!(self.events.front(), Some(Input::Mouse { kind: MouseKind::Pressed, at: At::Element, .. }))
            && page.owed_resize_observer_work()
        {
            let delivered = page.resize_observer_deliveries();
            let first = *self.resize_round.get_or_insert(delivered);
            if delivered == first {
                page.request_resize_observer_update_for_input();
                return Ok(None);
            }
        }
        // A stable box before the first move (`PointerStability::before_move`),
        // and again before the press: what the move's hover handlers render
        // (a control swapped in, a menu that shifts it) lands first.
        if matches!(
            self.events.front(),
            Some(Input::Mouse { kind: MouseKind::Moved | MouseKind::Pressed, at: At::Element, .. })
        ) && !self.stable_before_press(page_quiet, quiet_handles)?
        {
            return Ok(None);
        }
        let Some(next) = self.events.pop_front() else { return Ok(Some(self.result())) };
        if matches!(next, Input::Mouse { kind: MouseKind::Moved, at: At::Element, .. }) {
            if let Some(stability) = &mut self.stability {
                if stability.ready {
                    let ver = page.dom.borrow().version();
                    let sg = page.layout().scroll_generation();
                    let h = window_handles_issued(&page);
                    stability.verify_after_move = Some((ver, sg, h));
                } else {
                    *stability = PointerStability::default();
                }
            }
        }
        // The driver is the client driving the page: frames stay on the
        // short interval while a sequence runs.
        pyro_browser::note_client_activity();
        match next {
            Input::Mouse { kind, button, buttons, count, at } => {
                match at {
                    At::Element => {
                        if let Some(cached) = &self.cached_target {
                            if cached.matches(&page) {
                                self.m.x = cached.point.0;
                                self.m.y = cached.point.1;
                            } else {
                                self.cached_target = None;
                            }
                        }
                        if self.cached_target.is_none() {
                            let connected = page.dom.borrow().is_connected(self.id).unwrap_or(false);
                            if connected {
                                let (x, y) = pointer_target(&page, self.id, self.opts).map_err(|retry| match retry {
                                    Attempt::Retry(reason) => reason,
                                    _ => "element moved".to_owned(),
                                })?;
                                self.m.x = x;
                                self.m.y = y;
                                self.cached_target = CachedTarget::capture(&page, (x, y));
                            }
                        }
                    }
                    At::Here => {}
                    At::Release => {
                        let unchanged = self
                            .cached_target
                            .as_ref()
                            .is_some_and(|c| c.matches(&page) && c.point == (self.m.x, self.m.y));
                        if !unchanged {
                            let connected = page.dom.borrow().is_connected(self.id).unwrap_or(false);
                            // Hit testing lays the page out: no DOM borrow across it.
                            let hit = if connected {
                                pyro_webapi::layout_api::hit_test(&page, self.m.x, self.m.y)
                            } else {
                                None
                            };
                            let moved = connected && !hit.is_some_and(|hit| contains(&page.dom.borrow(), self.id, hit));
                            if moved {
                                if let Ok((x, y)) = pointer_target(&page, self.id, self.opts) {
                                    self.m.x = x;
                                    self.m.y = y;
                                }
                            }
                        }
                    }
                    At::Point(x, y) => {
                        self.m.x = x;
                        self.m.y = y;
                    }
                }
                self.m.button = button;
                self.m.buttons = buttons;
                self.m.click_count = count;
                let intercept = self.drag.is_some() && kind == MouseKind::Moved && buttons & 1 != 0;
                match input::dispatch_mouse_intercepting_drags(&page, kind, &self.m, intercept) {
                    Ok(Some(data)) => {
                        // A native drag source: HTML drag and drop takes over
                        // from the pointer moves.
                        let Some(drag) = &mut self.drag else { return Ok(None) };
                        let (mid_x, mid_y) = ((drag.x0 + drag.x1) / 2.0, (drag.y0 + drag.y1) / 2.0);
                        let (x1, y1) = (drag.x1, drag.y1);
                        drag.native = Some(data);
                        self.events = [
                            Input::Drag { kind: input::DragKind::Enter, x: mid_x, y: mid_y },
                            Input::Drag { kind: input::DragKind::Over, x: x1, y: y1 },
                            Input::Drag { kind: input::DragKind::Drop, x: x1, y: y1 },
                            Input::Mouse {
                                kind: MouseKind::Released,
                                button: MouseButton::Left,
                                buttons: 0,
                                count: 0,
                                at: At::Point(x1, y1),
                            },
                        ]
                        .into_iter()
                        .collect();
                    }
                    Ok(None) => {
                        if kind == MouseKind::Pressed {
                            if let Some(drag) = &mut self.drag {
                                drag.x0 = self.m.x;
                                drag.y0 = self.m.y;
                                super::dom::reveal(&page, drag.to);
                                if let Some(target) = visible_box(&page, drag.to) {
                                    let shown = clipped_box(&page, drag.to, target).unwrap_or(target);
                                    drag.x1 = shown.x + shown.width / 2.0;
                                    drag.y1 = shown.y + shown.height / 2.0;
                                }
                                let (x0, y0, x1, y1) = (drag.x0, drag.y0, drag.x1, drag.y1);
                                let mouse = |kind, button, buttons, count, x, y| Input::Mouse {
                                    kind,
                                    button,
                                    buttons,
                                    count,
                                    at: At::Point(x, y),
                                };
                                // A first small move past the drag threshold, then the target. A move
                                // that starts a native drag replaces the rest (`Sequence::advance`).
                                self.events.extend([
                                    mouse(MouseKind::Moved, MouseButton::None, 1, 0, x0 + 12.0, y0 + 12.0),
                                    mouse(MouseKind::Moved, MouseButton::None, 1, 0, (x0 + x1) / 2.0, (y0 + y1) / 2.0),
                                    mouse(MouseKind::Moved, MouseButton::None, 1, 0, x1, y1),
                                    mouse(MouseKind::Released, MouseButton::Left, 0, 1, x1, y1),
                                ]);
                            }
                        }
                    }
                    // The release that ends a native drag is best effort.
                    Err(_) if kind == MouseKind::Released && self.native_drag() => {}
                    Err(e) => return Err(e),
                }
            }
            Input::Drag { kind, x, y } => {
                let Some(data) = self.drag.as_ref().and_then(|d| d.native.as_ref()) else {
                    return Err("drag data is gone".into());
                };
                input::dispatch_drag(&page, kind, x, y, data, self.m.modifiers)?;
            }
        }
        Ok(if self.events.is_empty() { Some(self.result()) } else { None })
    }

    fn stable_before_press(
        &mut self,
        page_quiet: bool,
        quiet_handles: &mut Option<(Weak<PageDom>, u32)>,
    ) -> Result<bool, String> {
        let Some(stability) = &mut self.stability else { return Ok(true) };
        if self.opts.force {
            return Ok(true);
        }
        if stability.ready {
            if let Some((ver, sg, h_before)) = stability.verify_after_move.take() {
                let dom_unchanged = {
                    let dom = self.page.dom.borrow();
                    dom.version() == ver && dom.is_connected(self.id).unwrap_or(false)
                };
                let scroll_unchanged = self.page.layout().scroll_generation() == sg;
                let handles_unchanged = h_before.is_some() && window_handles_issued(&self.page) == h_before;
                let animating = self.page.moving_animation_frame_interval().is_some();
                let scrolling = pyro_webapi::smooth_scroll::running(&self.page);
                let same_bounds = dom_unchanged
                    && scroll_unchanged
                    && handles_unchanged
                    && page_quiet
                    && !animating
                    && !scrolling
                    && stability.previous.is_some_and(|(prev, _)| visible_box(&self.page, self.id) == Some(prev));
                if same_bounds {
                    return Ok(true);
                }
                *stability = PointerStability::default();
            } else {
                return Ok(true);
            }
        }
        if let Some(frame) = &stability.frame {
            if !frame.get() {
                return Ok(false);
            }
            let connected = self.page.dom.borrow().is_connected(self.id).unwrap_or(false);
            let target = if connected {
                super::dom::reveal(&self.page, self.id);
                self.id
            } else {
                pyro_webapi::layout_api::hit_test(&self.page, self.m.x, self.m.y).ok_or("no replacement at pointer")?
            };
            let bounds = visible_box(&self.page, target).ok_or("element is not visible")?;
            let now = Instant::now();
            // Only a moving geometry animation or transition can move the box
            // between frames with no DOM change; paint-only animations (e.g.
            // `animate-pulse` opacity) cannot, so two frames alike suffice.
            let span = if stability.span.is_zero() || self.page.geometry_animation_frame_interval().is_none() {
                Duration::ZERO
            } else {
                stability.span
            };
            match stability.previous {
                Some((previous, at)) if previous == bounds && now.duration_since(at) >= span => {
                    stability.ready = true;
                    if let Some(h_before) = stability.handles_before_frame {
                        if window_handles_issued(&self.page) == Some(h_before) {
                            *quiet_handles = Some((Rc::downgrade(&self.page), h_before));
                        }
                    }
                    return Ok(true);
                }
                Some((previous, _)) if previous == bounds => {}
                _ => stability.previous = Some((bounds, now)),
            }
        }
        let realm = self.page.main_world_realm().ok_or("page has no realm")?;
        stability.handles_before_frame = window_handles_issued(&self.page);
        stability.frame = Some(pyro_browser::request_native_frame(&realm).map_err(|error| error.to_string())?);
        Ok(false)
    }

    /// The animation frame the press waits on for its stability check, while
    /// it has not run.
    fn stability_frame(&self) -> Option<Rc<Cell<bool>>> {
        let stability = self.stability.as_ref().filter(|s| !s.ready && !self.opts.force)?;
        stability.frame.clone().filter(|frame| !frame.get())
    }

    fn wait_diagnostics(&self) -> String {
        let press_next = matches!(self.events.front(), Some(Input::Mouse { kind: MouseKind::Pressed, .. }));
        let stability = self
            .stability
            .as_ref()
            .map(|state| (state.ready, state.frame.as_ref().map(|frame| frame.get()), state.previous));
        let (observers, queued, wake, next) = self.page.resize_observer_work_state();
        format!(
            "press_next={press_next}, resize_pending={}, resize_observers={observers}, resize_callback_queued={queued}, resize_wake_queued={wake}, resize_next_gather_ms={:?}, stability(ready,frame_done,previous)={stability:?}",
            self.page.owed_resize_observer_work(),
            next.map(|delay| delay.as_secs_f64() * 1000.0),
        )
    }

    fn native_drag(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.native.is_some())
    }

    fn result(&self) -> Value {
        match &self.drag {
            Some(d) => json!({ "native": d.native.is_some() }),
            None => json!({}),
        }
    }
}

pub(super) struct Waiter {
    job: Job,
    phase: Phase,
    step_deadline: Instant,
    /// Document and DOM version the last try saw.
    doc: Weak<PageDom>,
    seen: u64,
    reason: String,
    /// A `url` step: tried again at this time (the URL can change without
    /// the DOM, e.g. `pushState`).
    poll_at: Option<Instant>,
}

/// How often a `url` step looks again.
const URL_POLL: Duration = Duration::from_millis(25);
/// How soon an action step whose element was not ready is tried again when
/// nothing in the DOM changes (see [`EngineHost::park_retry`]).
const ACT_POLL: Duration = Duration::from_millis(100);

/// A parked run's deadline published to [`RunningCommand`] for the watchdog.
struct PublishedDeadline {
    session: Rc<str>,
    id: u64,
    at: Instant,
    message: String,
    /// For `Phase::Await`: once settled, the watchdog must not fail the step
    /// even if the remainder of the current JS turn runs past `at`.
    settled: Option<Settlement>,
}

/// The command running on the browser thread now (a page command, or a
/// `Pyro.run` driven between commands), shared with the connection's
/// watchdog check (conn.rs `check_during_script`): a `Pyro.cancelRun` for
/// its session that arrives while its script runs stops the script, which
/// cannot finish on its own (`while (true) {}`), and the run then answers
/// that it was cancelled.
#[derive(Default)]
pub(crate) struct RunningCommand {
    /// Session and command id running now; `None` between commands.
    now: RefCell<Option<(Rc<str>, u64)>>,
    /// The command whose script a `Pyro.cancelRun` stopped, until that
    /// cancel is handled.
    stopped: RefCell<Option<(Rc<str>, u64)>>,
    /// Parked runs: session, command id, when the current step times out,
    /// and the error it then fails with ([`EngineHost::publish_deadlines`]).
    deadlines: RefCell<Vec<PublishedDeadline>>,
    /// Runs answered with their step's timeout while page JavaScript held
    /// the thread ([`RunningCommand::expired`]): dropped, unanswered again,
    /// once the engine gets to them.
    answered: RefCell<Vec<(Rc<str>, u64)>>,
}

/// How long past a step's deadline page JavaScript may hold the thread
/// before the watchdog answers the run itself.
const BUSY_DEADLINE_GRACE: Duration = Duration::from_millis(100);

/// Restores the command that was running before ([`RunningCommand::enter`]).
pub(super) struct RunningGuard {
    running: Rc<RunningCommand>,
    previous: Option<(Rc<str>, u64)>,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        *self.running.now.borrow_mut() = self.previous.take();
    }
}

impl RunningCommand {
    /// `session`'s command `id` runs until the guard drops. Nests: a run
    /// driven while a command flushes puts the command back when it is done.
    pub(super) fn enter(self: &Rc<Self>, session: Rc<str>, id: u64) -> RunningGuard {
        let previous = self.now.replace(Some((session, id)));
        RunningGuard { running: self.clone(), previous }
    }

    /// Whether `text`, a message read while a script runs, is a
    /// `Pyro.cancelRun` for the session whose command runs that script: the
    /// script is then stopped, and the command remembered as stopped. Only
    /// a message naming the method is parsed.
    pub(crate) fn cancels(&self, text: &str) -> bool {
        if !text.contains("\"Pyro.cancelRun\"") {
            return false;
        }
        let Some(now) = self.now.borrow().clone() else { return false };
        #[derive(Deserialize)]
        struct Message {
            method: String,
            #[serde(rename = "sessionId")]
            session_id: Option<String>,
        }
        let Ok(m) = serde_json::from_str::<Message>(text) else { return false };
        if m.method != "Pyro.cancelRun" || m.session_id.as_deref() != Some(&*now.0) {
            return false;
        }
        *self.stopped.borrow_mut() = Some(now);
        true
    }

    /// The runs whose step timed out (with the grace) while JavaScript runs:
    /// polled by the connection's watchdog (conn.rs `check_during_script`),
    /// which sends these errors at once, as Playwright's client-side
    /// timeout does while the page is busy. The engine drops the runs when
    /// it next serves its waiters.
    pub(crate) fn expired(&self, now: Instant) -> Vec<(Rc<str>, u64, String)> {
        let mut deadlines = self.deadlines.borrow_mut();
        let should_expire = |d: &PublishedDeadline| {
            now >= d.at + BUSY_DEADLINE_GRACE && !d.settled.as_ref().is_some_and(|s| s.borrow().is_some())
        };
        if !deadlines.iter().any(should_expire) {
            return Vec::new();
        }
        let mut out = Vec::new();
        deadlines.retain(|d| {
            if !should_expire(d) {
                return true;
            }
            out.push((d.session.clone(), d.id, d.message.clone()));
            false
        });
        self.answered.borrow_mut().extend(out.iter().map(|(s, id, _)| (s.clone(), *id)));
        out
    }

    /// Whether the watchdog answered `session`'s run `id` already.
    fn was_answered(&self, session: &str, id: u64) -> bool {
        self.answered.borrow().iter().any(|(s, i)| &**s == session && *i == id)
    }

    fn forget_answered(&self, session: &str, id: u64) {
        self.answered.borrow_mut().retain(|(s, i)| !(&**s == session && *i == id));
    }

    /// Whether a cancel stopped the script of the command running now.
    fn stopped_now(&self) -> bool {
        let now = self.now.borrow();
        now.is_some() && *self.stopped.borrow() == *now
    }

    /// The id of `session`'s command whose script a cancel stopped, taken.
    fn take_stopped(&self, session: &str) -> Option<u64> {
        let mut stopped = self.stopped.borrow_mut();
        match stopped.as_ref() {
            Some((s, _)) if &**s == session => stopped.take().map(|(_, id)| id),
            _ => None,
        }
    }
}

impl Waiter {
    /// What a cancelled run answers (`Pyro.cancelRun`): that it was
    /// cancelled, at which step, and what the step was still waiting for, as
    /// a timeout would report it; or, `stopped`, that a script it ran was
    /// still running (and was stopped).
    fn cancelled(&self, browser: &Browser, stopped: bool) -> CdpError {
        let step = self.job.steps.get(self.job.index).map(|(s, _)| s.describe()).unwrap_or_default();
        let waiting = match &self.phase {
            _ if stopped => format!("{step}: the script it ran was still running and was stopped"),
            Phase::Try if self.reason.is_empty() => step,
            Phase::Try => format!("{step}: {}", self.reason),
            Phase::Load { dom_ready, .. } => {
                format!("waiting for {}", if *dom_ready { "DOMContentLoaded" } else { "load" })
            }
            Phase::Settle { after, .. } => match browser.page_work_since(self.job.pid, *after) {
                Some(work) if !work.quiet() => {
                    format!("waiting for the page to go quiet (pending {})", pending_json(&work))
                }
                _ => "waiting for the page to go quiet".into(),
            },
            Phase::Navigate => "waiting for navigation".into(),
            Phase::Deliver { .. } => "waiting for the replies it released to reach the page".into(),
            Phase::Await(_) => "waiting for the promise to settle".into(),
            Phase::Render(_) => "waiting for the screenshot".into(),
            Phase::Act { seq: Some(_), .. } => format!("{step}: dispatching its input events"),
            Phase::Act { seq: None, .. } => "waiting for the event-loop turn after the step".into(),
        };
        self.job.fail(CdpError::server(format!("cancelled: {waiting}")))
    }

    fn deadline(&self) -> Instant {
        let step = match &self.phase {
            Phase::Settle { since, until, navigating, requests, .. } => {
                if *navigating {
                    self.step_deadline
                } else if *requests {
                    self.step_deadline.min(*since + SETTLE_REQUEST_MAX)
                } else {
                    *until
                }
            }
            Phase::Deliver { until, .. } => *until,
            Phase::Act { hop: None, at, .. } => *at,
            _ => self.step_deadline,
        };
        match self.poll_at {
            Some(at) if matches!(self.phase, Phase::Try | Phase::Deliver { .. }) => step.min(at),
            _ => step,
        }
    }

    /// A `request`, `download` or `popup` step: tried again when the log
    /// it waits on grows.
    fn waits_on_log(&self) -> bool {
        matches!(self.phase, Phase::Try)
            && self.job.steps.get(self.job.index).is_some_and(|(s, _)| {
                matches!(s.as_ref(), Step::Request(_) | Step::Download { .. } | Step::Popup { .. })
            })
    }

    /// `PYRO_RUN_STEP_TRACE`: the run is parked from `now` on (or still is,
    /// one loop task later); what it waits in and what the page has pending.
    fn trace_wait(&self, browser: &Browser, now: Instant) {
        let Some(trace) = &self.job.trace else { return };
        let (phase, after) = match &self.phase {
            Phase::Try => ("try", 0),
            Phase::Load { .. } => ("load", 0),
            Phase::Settle { after, .. } => ("settle", *after),
            Phase::Navigate => ("navigate", 0),
            Phase::Deliver { .. } => ("deliver", 0),
            Phase::Await(_) => ("await", 0),
            Phase::Render(_) => ("render", 0),
            Phase::Act { seq: None, .. } => ("turn", 0),
            Phase::Act { .. } => ("act", 0),
        };
        trace.waits.mark(Some((phase, waiting_on(browser.page_work_since(self.job.pid, after)))), now);
    }

    /// Whether driving it can make progress.
    fn ready(&self, browser: &Browser, now: Instant) -> bool {
        if now >= self.deadline() {
            return true;
        }
        match &self.phase {
            Phase::Try if self.waits_on_log() => false,
            Phase::Try if self.poll_at.is_some_and(|at| now >= at) => true,
            // An action step also goes again as soon as the DOM changes.
            Phase::Try
                if self.poll_at.is_some()
                    && !self
                        .job
                        .steps
                        .get(self.job.index)
                        .is_some_and(|(s, _)| matches!(s.as_ref(), Step::Act { .. })) =>
            {
                false
            }
            Phase::Try => match self.doc.upgrade() {
                Some(doc) => {
                    doc.is_disposed()
                        || doc.dom.borrow().version() != self.seen
                        || browser
                            .page(self.job.pid)
                            .and_then(|p| p.main_frame.page_dom.as_ref())
                            .is_some_and(|active| !Rc::ptr_eq(active, &doc))
                }
                None => true,
            },
            Phase::Load { loader, dom_ready, navigation } => {
                load_reached(browser, self.job.pid, loader, *dom_ready, *navigation)
            }
            // Quiet, or held by nothing but a paced rendering update that
            // driving it brings forward.
            Phase::Settle { after, updates, .. } => browser
                .page_work_since(self.job.pid, *after)
                .is_none_or(|w| w.quiet() || (*updates > 0 && w.only_rendering())),
            Phase::Navigate => browser.page_work(self.job.pid).is_none_or(|w| w.navigations == 0),
            Phase::Deliver { requests, .. } => !undelivered(browser, self.job.pid, requests),
            Phase::Await(settled) => settled.borrow().is_some(),
            Phase::Render(settled) => settled.borrow().is_some(),
            Phase::Act { hop, at, seq, .. } => match hop {
                // A stability frame never runs in a document that went away.
                Some(done) => done.get() || seq.as_ref().is_some_and(|s| s.page.is_disposed()),
                None => now >= *at,
            },
        }
    }
}

#[derive(Default)]
pub(crate) struct Waiters {
    pub(super) list: Vec<Waiter>,
    selectors: RefCell<SelectorCache>,
    /// Last `(page, handles_issued)` proven free of active rAF loops by a completed stability frame.
    quiet_handles: Option<(Weak<PageDom>, u32)>,
    /// A page's request log grew since the waiters were last serviced.
    pub(super) log_changed: bool,
}

impl Waiters {
    /// Whether a waiter can make progress. Called between loop tasks.
    pub(super) fn ready(&self, browser: &Browser) -> bool {
        if self.list.is_empty() {
            return false;
        }
        let now = Instant::now();
        for w in &self.list {
            w.trace_wait(browser, now);
        }
        self.list.iter().any(|w| w.ready(browser, now))
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.list.iter().map(Waiter::deadline).min()
    }

    /// Virtual time: some run is waiting for its page to settle (or for a
    /// promise an `eval` returned), and every waiting run's page has nothing
    /// left but timers (no task, request or navigation), so only the clock
    /// holds them up. Not while a run waits for a check to hold: a check
    /// such as "the toast is shown" holds only for as long as real time
    /// keeps it, and jumping would skip past it.
    pub(super) fn only_timers_left(&self, browser: &Browser) -> bool {
        !self.list.is_empty()
            && self.list.iter().all(|w| {
                let work = match &w.phase {
                    Phase::Settle { after, .. } => browser.page_work_since(w.job.pid, *after),
                    Phase::Await(_) => browser.page_work(w.job.pid),
                    _ => return false,
                };
                work.is_some_and(|work| {
                    work.tasks == 0
                        && work.requests == 0
                        && work.observers == 0
                        && work.scrolls == 0
                        && work.navigations == 0
                })
            })
    }

    pub(super) fn clear(&mut self) {
        self.list.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Where a `Phase::Load` wait for `loader`'s document stands.
enum LoadState {
    /// Fetching or loading.
    Waiting,
    Reached,
    /// Another navigation superseded it before it committed: wait for that one.
    Follow(String),
    /// Neither committed nor pending: the navigation failed. Or, for a
    /// navigation, it committed an error document.
    Failed,
}

fn load_state(browser: &Browser, pid: PageId, loader: &str, dom_ready: bool, navigation: bool) -> LoadState {
    let Some(p) = browser.page(pid) else { return LoadState::Reached };
    let f = &p.main_frame;
    if f.loader_id.0 == loader {
        // A new window's failed navigation commits Chrome's error document
        // under its loader: the navigation failed all the same.
        if navigation && f.unreachable.is_some() {
            return LoadState::Failed;
        }
        let done = if dom_ready { f.dom_content_loaded } else { f.loaded };
        return if done { LoadState::Reached } else { LoadState::Waiting };
    }
    match p.pending_loader() {
        Some(pending) if pending.0 == loader => LoadState::Waiting,
        Some(pending) => LoadState::Follow(pending.0.clone()),
        None => LoadState::Failed,
    }
}

fn load_reached(browser: &Browser, pid: PageId, loader: &str, dom_ready: bool, navigation: bool) -> bool {
    !matches!(load_state(browser, pid, loader, dom_ready, navigation), LoadState::Waiting)
}

/// The document a `loaded` step waits for: the navigation being fetched
/// (a prepared page taken while booting), else the current document.
fn loader_to_wait_for(browser: &Browser, pid: PageId) -> String {
    let Some(p) = browser.page(pid) else { return String::new() };
    p.pending_loader().map_or_else(|| p.main_frame.loader_id.0.clone(), |l| l.0.clone())
}

/// Whether one of `requests` (replies a `release` let through to the page)
/// has yet to be handed to the page: its completion is queued on the page's
/// loop, if it has not run already, once this is false.
fn undelivered(browser: &Browser, pid: PageId, requests: &[pyro_net::RequestId]) -> bool {
    let net = browser.page(pid).and_then(|p| browser.context_net(p.context));
    net.is_some_and(|net| requests.iter().any(|id| net.in_flight(*id)))
}

/// `{"tasks": 1, "requests": 2, ...}`: the kinds of work still pending.
fn pending_json(work: &pyro_browser::PageWork) -> Value {
    let all = [
        ("tasks", work.tasks),
        ("requests", work.requests),
        ("timers", work.timers),
        ("frames", work.frames),
        ("observers", work.observers),
        ("scrolls", work.scrolls),
        ("navigations", work.navigations),
    ];
    Value::Object(all.into_iter().filter(|(_, n)| *n > 0).map(|(k, n)| (k.to_owned(), json!(n))).collect())
}

/// Posts a task that sets `done`, re-posting itself (up to `hops` times)
/// while other tasks are queued, so the tasks queued meanwhile run first.
fn post_marker(sched: Scheduler<Browser>, done: Rc<Cell<bool>>, hops: u32) {
    let next = sched.clone();
    sched.post(TaskSource::Internal, move |_| {
        if hops > 0 && next.pending_tasks() > 0 {
            post_marker(next, done, hops - 1);
        } else {
            done.set(true);
        }
    });
}

pub(super) fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    normalize_into(s, &mut out);
    out
}

/// Appends whitespace-normalized `s` into `out` without intermediate `Vec` allocations.
#[inline]
fn normalize_into(s: &str, out: &mut String) {
    let mut first = true;
    for word in s.split_whitespace() {
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(word);
    }
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Single-pass check for whether `s` is already ASCII and whitespace-normalized
/// (no non-ASCII bytes, no non-space ASCII whitespace, no leading/trailing space,
/// and no consecutive spaces).
#[inline]
fn is_normalized_ascii(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if bytes[0] == b' ' || bytes[bytes.len() - 1] == b' ' {
        return false;
    }
    let mut prev_space = false;
    for &b in bytes {
        if b >= 0x80 {
            return false;
        }
        if b == b' ' {
            if prev_space {
                return false;
            }
            prev_space = true;
        } else if b <= 0x0d && is_ascii_ws(b) {
            return false;
        } else {
            prev_space = false;
        }
    }
    true
}

/// Precomputed pattern for zero-allocation streaming whitespace-normalized text matching.
struct PreparedPattern<'a> {
    regex: Option<&'a regress::Regex>,
    regex_prefilter: Option<&'a RegexPrefilter>,
    /// Normalized `want` text (lowercased when `!case_sensitive && regex.is_none()`).
    normalized: String,
    exact: bool,
    case_sensitive: bool,
    ascii: bool,
    /// KMP failure table for ASCII substring matching (`normalized.len() <= 64`).
    kmp: [u8; 64],
}

impl<'a> PreparedPattern<'a> {
    fn new(pat: &'a Pattern, exact: bool) -> Self {
        Self::new_with(pat, exact, exact)
    }

    fn new_substring_case_sensitive(pat: &'a Pattern) -> Self {
        Self::new_with(pat, false, true)
    }

    fn new_with(pat: &'a Pattern, exact: bool, case_sensitive: bool) -> Self {
        if let Some(c) = &pat.compiled {
            return Self {
                regex: Some(&c.regex),
                regex_prefilter: c.prefilter.as_ref(),
                normalized: String::new(),
                exact,
                case_sensitive,
                ascii: false,
                kmp: [0; 64],
            };
        }
        let norm = normalize(&pat.text);
        let normalized = if case_sensitive { norm } else { norm.to_lowercase() };
        let ascii = normalized.is_ascii();
        let mut kmp = [0u8; 64];
        if ascii && !exact && !normalized.is_empty() && normalized.len() <= 64 {
            let nb = normalized.as_bytes();
            let mut j = 0usize;
            for i in 1..nb.len() {
                while j > 0 && nb[i] != nb[j] {
                    j = kmp[j - 1] as usize;
                }
                if nb[i] == nb[j] {
                    j += 1;
                }
                kmp[i] = j as u8;
            }
        }
        Self { regex: None, regex_prefilter: None, normalized, exact, case_sensitive, ascii, kmp }
    }

    #[inline]
    fn can_stream_ascii(&self) -> bool {
        self.regex.is_none() && self.ascii && (self.exact || self.normalized.len() <= 64)
    }

    #[inline]
    fn matches_str(&self, have: &str) -> bool {
        if let Some(re) = self.regex {
            if let Some(pf) = self.regex_prefilter {
                if !pf.passes_raw(have) {
                    return false;
                }
            }
            let check = |s: &str| -> bool {
                self.regex_prefilter.is_none_or(|pf| pf.passes(s)) && re.find(s).is_some()
            };
            if is_normalized_ascii(have) {
                return check(have);
            }
            return check(&normalize(have));
        }
        if self.exact && self.ascii {
            if have.len() < self.normalized.len() {
                return false;
            }
            if have == self.normalized {
                return true;
            }
        }
        if self.can_stream_ascii() {
            let mut st = StreamTextState::new(self);
            if st.feed(have) {
                return true;
            }
            return st.finish();
        }
        let h = normalize(have);
        if self.exact {
            h == self.normalized
        } else if self.case_sensitive {
            h.contains(&self.normalized)
        } else if self.ascii {
            contains_ascii_icase(&h, &self.normalized)
        } else {
            h.to_lowercase().contains(&self.normalized)
        }
    }

    /// Zero-allocation stackless streaming check against `dom.text_content(root)` (`Filter::has_text`).
    fn matches_text_content(&self, dom: &Dom, root: NodeId) -> bool {
        if !self.can_stream_ascii() {
            let text = text_of(dom, root);
            return self.matches_str(&text);
        }
        if !self.exact && self.normalized.is_empty() {
            return true;
        }
        let mut st = StreamTextState::new(self);
        if let Some(done) = dom.for_each_text_in(root, |t| {
            if st.feed(t) {
                std::ops::ControlFlow::Break(true)
            } else if st.failed {
                std::ops::ControlFlow::Break(false)
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }) {
            return done;
        }
        st.finish()
    }

    /// Zero-allocation streaming check against Playwright's `ElementText` for `root`
    /// (respecting `skipped_for_text`, input button values, and `open_shadow_root`).
    fn matches_element_text(&self, dom: &Dom, root: NodeId) -> bool {
        if dom.element(root).is_ok() && skipped_for_text(dom, root) {
            return self.normalized.is_empty() && self.regex.is_none();
        }
        if !self.exact && self.normalized.is_empty() && self.regex.is_none() {
            return true;
        }
        let mut st = StreamTextState::new(self);
        let mut stack = Vec::with_capacity(16);
        stack.push(root);
        while let Some(id) = stack.pop() {
            match dom.node(id).map(|n| &n.kind) {
                Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                    if st.feed(t) {
                        return true;
                    }
                    if st.failed {
                        return false;
                    }
                    continue;
                }
                Ok(NodeKind::Element(_)) => {
                    if skipped_for_text(dom, id) {
                        continue;
                    }
                    if local(dom, id) == Some("input")
                        && matches!(
                            dom.input_type(id),
                            Ok(pyro_dom::forms::InputType::Submit
                                | pyro_dom::forms::InputType::Button
                                | pyro_dom::forms::InputType::Reset)
                        )
                    {
                        let v = dom.value(id).unwrap_or_default();
                        if st.feed(&v) {
                            return true;
                        }
                        if st.failed {
                            return false;
                        }
                        continue;
                    }
                    if let Some(sr) = open_shadow_root(dom, id) {
                        stack.push(sr);
                    }
                }
                Ok(NodeKind::Fragment(_)) => {}
                _ => continue,
            }
            if let Ok(children) = dom.children(id) {
                let base = stack.len();
                for c in children {
                    match dom.node(c).map(|n| &n.kind) {
                        Ok(NodeKind::Text(_) | NodeKind::CData(_) | NodeKind::Element(_)) => stack.push(c),
                        _ => {}
                    }
                }
                stack[base..].reverse();
            }
        }
        st.finish()
    }
}

/// Streaming whitespace-normalizing ASCII matcher (exact or KMP substring, zero allocations).
struct StreamTextState<'a> {
    pat: &'a PreparedPattern<'a>,
    started: bool,
    pending_space: bool,
    matched: usize,
    failed: bool,
}

impl<'a> StreamTextState<'a> {
    #[inline]
    fn new(pat: &'a PreparedPattern<'a>) -> Self {
        Self { pat, started: false, pending_space: false, matched: 0, failed: false }
    }

    #[inline]
    fn push_byte(&mut self, b: u8) -> bool {
        let nb = self.pat.normalized.as_bytes();
        if self.pat.exact {
            if self.matched >= nb.len() || nb[self.matched] != b {
                self.failed = true;
                return false;
            }
            self.matched += 1;
            false
        } else {
            if nb.is_empty() {
                return true;
            }
            let lb = if self.pat.case_sensitive { b } else { b.to_ascii_lowercase() };
            let mut j = self.matched;
            while j > 0 && nb[j] != lb {
                j = self.pat.kmp[j - 1] as usize;
            }
            if nb[j] == lb {
                j += 1;
                if j == nb.len() {
                    self.matched = j;
                    return true;
                }
            }
            self.matched = j;
            false
        }
    }

    #[inline]
    fn reset(&mut self) {
        self.started = false;
        self.pending_space = false;
        self.matched = 0;
        self.failed = false;
    }

    #[inline]
    fn feed(&mut self, chunk: &str) -> bool {
        if self.failed {
            return false;
        }
        if !self.pat.exact && self.pat.normalized.is_empty() {
            return true;
        }
        if chunk.is_ascii() {
            let bytes = chunk.as_bytes();
            if !self.pat.exact {
                let first = self.pat.normalized.as_bytes()[0];
                let icase_first = !self.pat.case_sensitive && first.is_ascii_lowercase();
                let mut i = 0usize;
                loop {
                    if self.matched == 0 {
                        let tail = &bytes[i..];
                        let pos = if icase_first {
                            tail.iter().position(|&b| (b | 0x20) == first)
                        } else {
                            tail.iter().position(|&b| b == first)
                        };
                        let Some(p) = pos else {
                            return false;
                        };
                        self.pending_space = false;
                        self.started = true;
                        i += p;
                    }
                    if i >= bytes.len() {
                        return false;
                    }
                    let b = bytes[i];
                    i += 1;
                    if is_ascii_ws(b) {
                        if self.started {
                            self.pending_space = true;
                        }
                    } else {
                        if self.pending_space {
                            self.pending_space = false;
                            if self.push_byte(b' ') {
                                return true;
                            }
                        }
                        self.started = true;
                        if self.push_byte(b) {
                            return true;
                        }
                    }
                }
            }
            for &b in bytes {
                if is_ascii_ws(b) {
                    if self.started {
                        self.pending_space = true;
                    }
                } else {
                    if self.pending_space {
                        self.pending_space = false;
                        if self.push_byte(b' ') {
                            return true;
                        }
                        if self.failed {
                            return false;
                        }
                    }
                    self.started = true;
                    if self.push_byte(b) {
                        return true;
                    }
                    if self.failed {
                        return false;
                    }
                }
            }
        } else {
            for c in chunk.chars() {
                if c.is_whitespace() {
                    if self.started {
                        self.pending_space = true;
                    }
                } else {
                    if self.pending_space {
                        self.pending_space = false;
                        if self.push_byte(b' ') {
                            return true;
                        }
                        if self.failed {
                            return false;
                        }
                    }
                    self.started = true;
                    if c.is_ascii() {
                        if self.push_byte(c as u8) {
                            return true;
                        }
                        if self.failed {
                            return false;
                        }
                    } else if self.pat.exact {
                        // Exact ASCII needle cannot match a non-ASCII char.
                        self.failed = true;
                        return false;
                    } else {
                        // Handle rare non-ASCII chars whose `.to_lowercase()` yields ASCII
                        // (e.g. U+0130 'İ' -> "i\u{0307}", U+212A 'K' -> 'k').
                        for lc in c.to_lowercase() {
                            if lc.is_ascii() {
                                if self.push_byte(lc as u8) {
                                    return true;
                                }
                            } else {
                                self.matched = 0;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    #[inline]
    fn finish(&self) -> bool {
        if self.failed {
            return false;
        }
        if self.pat.exact {
            self.matched == self.pat.normalized.len()
        } else {
            self.pat.normalized.is_empty()
        }
    }
}

fn text_matches(have: &str, want: &str, exact: bool) -> bool {
    let pat = Pattern { text: want.to_owned(), compiled: None };
    PreparedPattern::new(&pat, exact).matches_str(have)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RegexPrefilter {
    /// Up to 4 required ASCII literal substrings (all must appear in any match).
    literals: Vec<String>,
    /// Up to 4 whitespace-free ASCII tokens extracted from `literals`, checked on raw text.
    raw_tokens: Vec<String>,
    icase: bool,
    /// Lower bound on matched string length (sum of literal lengths).
    min_len: usize,
}

impl RegexPrefilter {
    #[inline]
    fn passes(&self, s: &str) -> bool {
        if s.len() < self.min_len {
            return false;
        }
        if self.icase {
            self.literals.iter().all(|lit| contains_ascii_icase(s, lit))
        } else {
            self.literals.iter().all(|lit| s.contains(lit.as_str()))
        }
    }

    #[inline]
    fn passes_raw(&self, raw: &str) -> bool {
        if raw.len() < self.min_len {
            return false;
        }
        if self.icase {
            self.raw_tokens.iter().all(|tok| contains_ascii_icase(raw, tok))
        } else {
            self.raw_tokens.iter().all(|tok| raw.contains(tok.as_str()))
        }
    }
}

#[derive(Debug)]
struct CompiledRegex {
    flags: String,
    regex: regress::Regex,
    prefilter: Option<RegexPrefilter>,
}

fn compile_regex_cached(pattern: &str, flags: &str) -> Result<std::sync::Arc<CompiledRegex>, String> {
    if let Some(f) = flags.chars().find(|f| !matches!(f, 'i' | 'm' | 's')) {
        return Err(format!("unsupported regex flag {f:?}"));
    }
    thread_local! {
        static REGEX_CACHE: RefCell<Vec<(String, String, std::sync::Arc<CompiledRegex>)>> =
            const { RefCell::new(Vec::new()) };
    }
    const MAX_CACHED_REGEX: usize = 64;
    REGEX_CACHE.with(|cache| {
        let mut c = cache.borrow_mut();
        if let Some(pos) = c.iter().rposition(|(p, f, _)| p == pattern && f == flags) {
            if pos + 1 < c.len() {
                let e = c.remove(pos);
                let arc = std::sync::Arc::clone(&e.2);
                c.push(e);
                return Ok(arc);
            }
            return Ok(std::sync::Arc::clone(&c[pos].2));
        }
        let re = regress::Regex::with_flags(pattern, flags)
            .map_err(|e| format!("invalid regex {pattern:?}: {e}"))?;
        let prefilter = extract_regex_literals(pattern, flags);
        let compiled = std::sync::Arc::new(CompiledRegex { flags: flags.to_owned(), regex: re, prefilter });
        if c.len() >= MAX_CACHED_REGEX {
            c.remove(0);
        }
        c.push((pattern.to_owned(), flags.to_owned(), std::sync::Arc::clone(&compiled)));
        Ok(compiled)
    })
}

/// A string to match (see `Locator::exact`), or `{"regex": "...", "flags": "i"}`
/// tested against the whitespace-normalized text.
#[derive(Clone, Debug)]
pub(super) struct Pattern {
    pub(super) text: String,
    /// ECMAScript semantics (look-around, backreferences), like a JS `RegExp`,
    /// paired with extracted required ASCII literals for O(N) pre-filtering.
    compiled: Option<std::sync::Arc<CompiledRegex>>,
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && match (&self.compiled, &other.compiled) {
                (None, None) => true,
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b) || a.flags == b.flags,
                _ => false,
            }
    }
}

impl Eq for Pattern {}

impl std::hash::Hash for Pattern {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.text.hash(state);
        match &self.compiled {
            None => 0u8.hash(state),
            Some(c) => {
                1u8.hash(state);
                c.flags.hash(state);
            }
        }
    }
}

/// Extracts guaranteed-present ASCII literal substrings of length >= 2 from an
/// unalternated regex pattern so non-matching strings can be rejected without
/// running the regex engine. Returns `None` conservatively on top-level `|`,
/// non-ASCII patterns, or `(?...)` groups.
fn extract_regex_literals(pattern: &str, flags: &str) -> Option<RegexPrefilter> {
    if !pattern.is_ascii() {
        return None;
    }
    let b = pattern.as_bytes();
    let mut runs: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_class = false;
    let mut i = 0usize;
    let flush = |cur: &mut String, runs: &mut Vec<String>| {
        if cur.len() >= 2 {
            runs.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    };
    while i < b.len() {
        if in_class {
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if b[i] == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'\\' if depth > 0 => {
                i += if i + 1 < b.len() { 2 } else { 1 };
            }
            b'\\' => {
                if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() {
                    let ch = b[i + 1];
                    let next = b.get(i + 2).copied();
                    let optional = matches!(next, Some(b'?' | b'*'))
                        || (next == Some(b'{') && b.get(i + 3).copied() == Some(b'0'));
                    if optional {
                        flush(&mut cur, &mut runs);
                    } else {
                        cur.push(ch as char);
                        if matches!(next, Some(b'+' | b'{')) {
                            flush(&mut cur, &mut runs);
                        }
                    }
                    i += 2;
                } else {
                    flush(&mut cur, &mut runs);
                    i = match b.get(i + 1).copied() {
                        Some(b'x') => (i + 4).min(b.len()),
                        Some(b'u') => {
                            if b.get(i + 2) == Some(&b'{') {
                                let mut j = i + 3;
                                while j < b.len() && b[j] != b'}' {
                                    j += 1;
                                }
                                (j + 1).min(b.len())
                            } else {
                                (i + 6).min(b.len())
                            }
                        }
                        Some(b'c') => (i + 3).min(b.len()),
                        Some(b'p' | b'P') => {
                            if b.get(i + 2) == Some(&b'{') {
                                let mut j = i + 3;
                                while j < b.len() && b[j] != b'}' {
                                    j += 1;
                                }
                                (j + 1).min(b.len())
                            } else {
                                (i + 2).min(b.len())
                            }
                        }
                        Some(b'k') => {
                            if b.get(i + 2) == Some(&b'<') {
                                let mut j = i + 3;
                                while j < b.len() && b[j] != b'>' {
                                    j += 1;
                                }
                                (j + 1).min(b.len())
                            } else {
                                (i + 2).min(b.len())
                            }
                        }
                        Some(b'0'..=b'9') => {
                            let mut j = i + 2;
                            while j < b.len() && b[j].is_ascii_digit() {
                                j += 1;
                            }
                            j
                        }
                        Some(_) => i + 2,
                        None => i + 1,
                    };
                }
            }
            b'[' => {
                flush(&mut cur, &mut runs);
                in_class = true;
                i += 1;
            }
            b'(' => {
                flush(&mut cur, &mut runs);
                if i + 1 < b.len() && b[i + 1] == b'?' {
                    return None;
                }
                depth += 1;
                i += 1;
            }
            b')' => {
                flush(&mut cur, &mut runs);
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ if depth > 0 => {
                i += 1;
            }
            b'|' => return None,
            b'^' | b'$' | b'.' | b'*' | b'+' | b'?' | b'}' => {
                flush(&mut cur, &mut runs);
                i += 1;
            }
            b'{' => {
                flush(&mut cur, &mut runs);
                i += 1;
                while i < b.len() && b[i] != b'}' {
                    i += 1;
                }
                if i < b.len() {
                    i += 1;
                }
            }
            ch => {
                let next = b.get(i + 1).copied();
                let optional = matches!(next, Some(b'?' | b'*'))
                    || (next == Some(b'{') && b.get(i + 2).copied() == Some(b'0'));
                if optional {
                    flush(&mut cur, &mut runs);
                } else {
                    cur.push(ch as char);
                    if matches!(next, Some(b'+' | b'{')) {
                        flush(&mut cur, &mut runs);
                    }
                }
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut runs);
    if runs.is_empty() {
        return None;
    }
    let min_len = runs.iter().map(String::len).sum();
    if runs.len() > 4 {
        runs.sort_by(|a, b| b.len().cmp(&a.len()));
        runs.truncate(4);
    }
    let icase = flags.contains('i');
    if icase {
        for r in &mut runs {
            *r = r.to_ascii_lowercase();
        }
    }
    let mut raw_tokens: Vec<String> = Vec::new();
    for r in &runs {
        for tok in r.split_ascii_whitespace() {
            if tok.len() >= 2 && !raw_tokens.iter().any(|t| t == tok) {
                raw_tokens.push(tok.to_owned());
            }
        }
    }
    raw_tokens.sort_by(|a, b| {
        let ad = a.bytes().any(|c| c.is_ascii_digit());
        let bd = b.bytes().any(|c| c.is_ascii_digit());
        bd.cmp(&ad).then_with(|| b.len().cmp(&a.len()))
    });
    raw_tokens.truncate(4);
    Some(RegexPrefilter { literals: runs, raw_tokens, icase, min_len })
}

impl<'de> Deserialize<'de> for Pattern {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Regex {
                regex: String,
                #[serde(default)]
                flags: String,
            },
        }
        Ok(match Raw::deserialize(d)? {
            Raw::Text(text) => Pattern { text, compiled: None },
            Raw::Regex { regex, flags } => {
                let compiled = compile_regex_cached(&regex, &flags).map_err(serde::de::Error::custom)?;
                Pattern { text: regex, compiled: Some(compiled) }
            }
        })
    }
}

impl Serialize for Pattern {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.compiled {
            Some(_) => json!({ "regex": self.text }).serialize(s),
            None => self.text.serialize(s),
        }
    }
}

impl Pattern {
    #[inline]
    fn regex(&self) -> Option<&regress::Regex> {
        self.compiled.as_ref().map(|c| &c.regex)
    }

    #[inline]
    fn is_regex(&self) -> bool {
        self.compiled.is_some()
    }

    #[inline]
    fn regex_prefilter_pass(&self, s: &str) -> bool {
        self.compiled.as_ref().and_then(|c| c.prefilter.as_ref()).is_none_or(|pf| pf.passes(s))
    }

    #[inline]
    fn regex_prefilter_raw_pass(&self, raw: &str) -> bool {
        self.compiled.as_ref().and_then(|c| c.prefilter.as_ref()).is_none_or(|pf| pf.passes_raw(raw))
    }

    pub(super) fn matches(&self, have: &str, exact: bool) -> bool {
        match &self.compiled {
            Some(c) => {
                if c.prefilter.as_ref().is_some_and(|pf| !pf.passes_raw(have)) {
                    return false;
                }
                if is_normalized_ascii(have) {
                    return c.prefilter.as_ref().is_none_or(|pf| pf.passes(have)) && c.regex.find(have).is_some();
                }
                let norm = normalize(have);
                c.prefilter.as_ref().is_none_or(|pf| pf.passes(&norm)) && c.regex.find(&norm).is_some()
            }
            None => text_matches(have, &self.text, exact),
        }
    }

    /// Against `have` as is: a case-sensitive substring, or the regex on the
    /// raw text (request bodies and header values).
    pub(super) fn matches_raw(&self, have: &str) -> bool {
        match &self.compiled {
            Some(c) => c.prefilter.as_ref().is_none_or(|pf| pf.passes(have)) && c.regex.find(have).is_some(),
            None => have.contains(&self.text),
        }
    }

    /// Against `have` as is: exact equality for a string, or the regex on the
    /// raw text (e.g. `data-testid` attribute matching).
    pub(super) fn matches_exact_raw(&self, have: &str) -> bool {
        match &self.compiled {
            Some(c) => c.prefilter.as_ref().is_none_or(|pf| pf.passes(have)) && c.regex.find(have).is_some(),
            None => have == self.text,
        }
    }
}

pub(super) fn local(dom: &Dom, id: NodeId) -> Option<&str> {
    match &dom.node(id).ok()?.kind {
        NodeKind::Element(e) if e.is_html() => Some(&e.name.local),
        _ => None,
    }
}

pub(super) fn attr<'d>(dom: &'d Dom, id: NodeId, name: &str) -> Option<&'d str> {
    dom.element(id).ok()?.attr(name)
}

/// An ARIA content attribute (`role`, `aria-*`), else the default semantics the element's
/// `ElementInternals` set for it.
pub(super) fn aria_attr<'d>(dom: &'d Dom, id: NodeId, name: &str) -> Option<&'d str> {
    attr(dom, id, name).or_else(|| dom.default_aria(id, name))
}

/// A JavaScript value as raw JSON (`null` when it has no JSON form).
fn raw_json_of(v: pyro_js::Value<'_>) -> Box<serde_json::value::RawValue> {
    v.to_json(0)
        .ok()
        .flatten()
        .and_then(|j| serde_json::value::RawValue::from_string(j).ok())
        .unwrap_or_else(|| serde_json::value::RawValue::from_string("null".to_owned()).unwrap())
}

pub(super) fn text_of(dom: &Dom, id: NodeId) -> String {
    dom.text_content(id).ok().flatten().unwrap_or_default()
}

fn elements(dom: &Dom, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    dom.descendants(root).into_iter().flatten().filter(|n| dom.element(*n).is_ok())
}

/// `aria-*` boolean attribute: `true` case-insensitively.
pub(super) fn aria_true(dom: &Dom, id: NodeId, name: &str) -> bool {
    aria_attr(dom, id, name).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// `id` and then its ancestor elements, nearest first (the `closest` order).
fn self_and_ancestors(dom: &Dom, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(id), move |n| dom.parent_element(*n).ok().flatten())
}

/// Whether `id` has an explicit `aria-labelledby` content attribute or `ElementInternals.ariaLabelledByElements`.
pub(super) fn has_aria_labelledby(dom: &Dom, id: NodeId) -> bool {
    aria_attr(dom, id, "aria-labelledby").is_some()
        || dom.aria_explicit_refs(id, "internals:aria-labelledby").is_some()
}

/// Playwright's `hasExplicitAccessibleName`: `<section>`/`<form>` are
/// landmarks only with an aria name.
pub(super) fn has_explicit_name(dom: &Dom, id: NodeId) -> bool {
    if aria_attr(dom, id, "aria-label").is_some_and(|l| !l.trim().is_empty()) {
        return true;
    }
    if has_aria_labelledby(dom, id) || dom.aria_explicit_refs(id, "aria-labelledby").is_some() {
        let doc = dom.root_node(id, true).unwrap_or(id);
        if id_refs(dom, doc, id, "aria-labelledby").is_some_and(|refs| {
            refs.iter().any(|r| {
                !text_of(dom, *r).trim().is_empty()
                    || aria_attr(dom, *r, "aria-label").is_some_and(|l| !l.trim().is_empty())
            })
        }) {
            return true;
        }
    }
    attr(dom, id, "title").is_some_and(|t| !t.trim().is_empty())
}

pub(super) fn has_minimum_group_attr(dom: &Dom, id: NodeId) -> bool {
    attr(dom, id, "autofocus").is_some() || attr(dom, id, "draggable").is_some() || attr(dom, id, "popover").is_some()
}

fn element_aria_ref_valid(dom: &Dom, el: NodeId, target: NodeId) -> bool {
    let (Ok(target_root), Ok(mut root)) = (dom.root_node(target, false), dom.root_node(el, false)) else {
        return false;
    };
    loop {
        if root == target_root {
            return true;
        }
        match dom.fragment_host(root) {
            Ok(Some(host)) => match dom.root_node(host, false) {
                Ok(r) => root = r,
                Err(_) => return false,
            },
            _ => return false,
        }
    }
}

fn explicit_id_refs(dom: &Dom, id: NodeId, name: &str, explicit: &[NodeId], element_scope: bool) -> Vec<NodeId> {
    let mut out = Vec::new();
    for &target in explicit {
        if !dom.is_connected(target).unwrap_or(false) {
            continue;
        }
        let valid = if element_scope {
            element_aria_ref_valid(dom, id, target)
        } else {
            matches!((dom.root_node(id, true), dom.root_node(target, true)), (Ok(a), Ok(b)) if a == b)
        };
        if !valid {
            continue;
        }
        let target = if name == "aria-owns" {
            target
        } else {
            let Some(target) = dom.resolve_reference_target(target).ok().flatten() else { continue };
            target
        };
        if !out.contains(&target) {
            out.push(target);
        }
    }
    out
}

/// The elements an IDREF list names, in order, each once (Playwright's
/// `getIdRefs`), or `None` without the attribute.
pub(super) fn id_refs(dom: &Dom, doc: NodeId, id: NodeId, name: &str) -> Option<Vec<NodeId>> {
    if let Some(explicit) = dom.aria_explicit_refs(id, name) {
        return Some(explicit_id_refs(dom, id, name, explicit, true));
    }
    let refs = match attr(dom, id, name) {
        Some(r) => r,
        None => {
            if let Some(suffix) = name.strip_prefix("aria-") {
                let internals_key = match suffix {
                    "actions" => Some("internals:aria-actions"),
                    "controls" => Some("internals:aria-controls"),
                    "describedby" => Some("internals:aria-describedby"),
                    "details" => Some("internals:aria-details"),
                    "errormessage" => Some("internals:aria-errormessage"),
                    "flowto" => Some("internals:aria-flowto"),
                    "labelledby" => Some("internals:aria-labelledby"),
                    "owns" => Some("internals:aria-owns"),
                    "activedescendant" => Some("internals:aria-activedescendant"),
                    _ => None,
                };
                if let Some(explicit) = internals_key.and_then(|k| dom.aria_explicit_refs(id, k)) {
                    return Some(explicit_id_refs(dom, id, name, explicit, false));
                }
            }
            return None;
        }
    };
    let root = dom.root_node(id, false).unwrap_or(doc);
    let mut out = Vec::new();
    for token in refs.split_ascii_whitespace() {
        let Some(target) = dom.get_element_by_id(root, token).ok().flatten() else { continue };
        // The reference target proposal leaves aria-owns outside its scope.
        let target = if name == "aria-owns" {
            target
        } else {
            let Some(target) = dom.resolve_reference_target(target).ok().flatten() else { continue };
            target
        };
        if !out.contains(&target) {
            out.push(target);
        }
    }
    Some(out)
}

/// Playwright's `validRoles`: the roles an explicit `role` may name.
const VALID_ROLES: &[&str] = &[
    "alert",
    "alertdialog",
    "application",
    "article",
    "banner",
    "blockquote",
    "button",
    "caption",
    "cell",
    "checkbox",
    "code",
    "columnheader",
    "combobox",
    "complementary",
    "contentinfo",
    "definition",
    "deletion",
    "dialog",
    "directory",
    "document",
    "emphasis",
    "feed",
    "figure",
    "form",
    "generic",
    "grid",
    "gridcell",
    "group",
    "heading",
    "img",
    "insertion",
    "link",
    "list",
    "listbox",
    "listitem",
    "log",
    "main",
    "mark",
    "marquee",
    "math",
    "meter",
    "menu",
    "menubar",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "navigation",
    "none",
    "note",
    "option",
    "paragraph",
    "presentation",
    "progressbar",
    "radio",
    "radiogroup",
    "region",
    "row",
    "rowgroup",
    "rowheader",
    "scrollbar",
    "search",
    "searchbox",
    "separator",
    "slider",
    "spinbutton",
    "status",
    "strong",
    "subscript",
    "superscript",
    "switch",
    "tab",
    "table",
    "tablist",
    "tabpanel",
    "term",
    "textbox",
    "time",
    "timer",
    "toolbar",
    "tooltip",
    "tree",
    "treegrid",
    "treeitem",
];

/// Roles that may not be named: Playwright's prohibited roles for
/// `aria-label` / `aria-labelledby` in `kGlobalAriaAttributes`.
const LABEL_PROHIBITED: &[&str] = &[
    "caption",
    "code",
    "deletion",
    "emphasis",
    "generic",
    "insertion",
    "paragraph",
    "presentation",
    "strong",
    "subscript",
    "superscript",
];

/// Playwright's `hasGlobalAriaAttribute(element, forRole)`.
fn has_global_aria(dom: &Dom, id: NodeId, role: &str) -> bool {
    const ANY: &[&str] = &[
        "aria-atomic",
        "aria-busy",
        "aria-controls",
        "aria-current",
        "aria-describedby",
        "aria-details",
        "aria-dropeffect",
        "aria-flowto",
        "aria-grabbed",
        "aria-hidden",
        "aria-keyshortcuts",
        "aria-live",
        "aria-owns",
        "aria-relevant",
    ];
    ANY.iter().any(|a| aria_attr(dom, id, a).is_some())
        || (!LABEL_PROHIBITED.contains(&role)
            && (aria_attr(dom, id, "aria-label").is_some() || has_aria_labelledby(dom, id)))
        || (role != "generic" && aria_attr(dom, id, "aria-roledescription").is_some())
}

/// JavaScript's `Number(s)` for an attribute value: whitespace trimmed, ""
/// is 0, hex/octal/binary prefixes and exponents allowed, NaN otherwise.
pub(super) fn js_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = t.strip_prefix(prefix) {
            return if !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix)) {
                digits.chars().fold(0.0, |acc, c| acc * radix as f64 + c.to_digit(radix).unwrap_or(0) as f64)
            } else {
                f64::NAN
            };
        }
    }
    let unsigned = t.strip_prefix(['+', '-']).unwrap_or(t);
    if unsigned == "Infinity" {
        return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    // A decimal literal: digits, an optional fraction, an optional exponent.
    let b = unsigned.as_bytes();
    let mut i = 0;
    let int = b.iter().take_while(|c| c.is_ascii_digit()).count();
    i += int;
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        i += frac;
    }
    if int + frac == 0 {
        return f64::NAN;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if exp == 0 {
            return f64::NAN;
        }
        i += exp;
    }
    if i != b.len() {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// Playwright's `isNativelyDisabled`: a native form control that is
/// disabled, or in a disabled `<optgroup>` / `<fieldset>`.
pub(super) fn natively_disabled(dom: &Dom, id: NodeId) -> bool {
    if !matches!(local(dom, id), Some("button" | "input" | "select" | "textarea" | "option" | "optgroup")) {
        return false;
    }
    dom.is_disabled(id).unwrap_or(false) || attr(dom, id, "disabled").is_some()
}

/// Playwright's `isFocusable`: not natively disabled, and natively
/// focusable or with a numeric `tabindex`.
fn pw_focusable(dom: &Dom, id: NodeId) -> bool {
    if natively_disabled(dom, id) {
        return false;
    }
    let native = match local(dom, id) {
        Some("button" | "details" | "select" | "textarea") => true,
        Some("a" | "area") => attr(dom, id, "href").is_some(),
        Some("input") => attr(dom, id, "hidden").is_none(),
        _ => false,
    };
    native || attr(dom, id, "tabindex").is_some_and(|t| !js_number(t).is_nan())
}

/// Playwright's `getAriaRole`: the first valid token of an explicit `role`
/// (case-sensitive), else the implicit role. `none` / `presentation` give
/// way to the implicit role on a focusable element or one with a global
/// `aria-*` attribute (`hasPresentationConflictResolution`).
pub(super) fn role_of(dom: &Dom, id: NodeId) -> Option<String> {
    role_of_str(dom, id).map(str::to_owned)
}

/// Zero-allocation variant of [`role_of`].
pub(super) fn role_of_str(dom: &Dom, id: NodeId) -> Option<&'static str> {
    let explicit = aria_attr(dom, id, "role")
        .and_then(|r| r.split(' ').map(str::trim).find_map(|t| VALID_ROLES.iter().copied().find(|&v| v == t)));
    match explicit {
        Some(r @ ("none" | "presentation")) => {
            let implicit = implicit_role_str(dom, id);
            let conflict = implicit.unwrap_or("");
            if has_global_aria(dom, id, conflict) || pw_focusable(dom, id) {
                implicit.or_else(|| (has_minimum_group_attr(dom, id) && local(dom, id) != Some("cite")).then_some("group"))
            } else if has_minimum_group_attr(dom, id) && local(dom, id) != Some("cite") {
                Some("group")
            } else {
                Some(r)
            }
        }
        Some("generic") => {
            if has_minimum_group_attr(dom, id) && local(dom, id) != Some("cite") {
                Some("group")
            } else {
                Some("generic")
            }
        }
        Some(r) => Some(r),
        // HTML-AAM minimum role: generic elements with autofocus/draggable/popover map to `group`.
        None => implicit_role_str(dom, id)
            .or_else(|| (has_minimum_group_attr(dom, id) && local(dom, id) != Some("cite")).then_some("group")),
    }
}

/// Implicit ARIA role, by Playwright's `kImplicitRoleByTagName`.
pub(super) fn implicit_role(dom: &Dom, id: NodeId) -> Option<String> {
    implicit_role_str(dom, id).map(str::to_owned)
}

/// Zero-allocation variant of [`implicit_role`].
pub(super) fn implicit_role_str(dom: &Dom, id: NodeId) -> Option<&'static str> {
    // `<header>`/`<footer>` are landmarks only outside sectioning content.
    let in_sectioning = || {
        self_and_ancestors(dom, id).skip(1).any(|a| {
            (matches!(local(dom, a), Some("article" | "aside" | "main" | "nav" | "section"))
                && attr(dom, a, "role").is_none())
                || attr(dom, a, "role").is_some_and(|r| {
                    r.eq_ignore_ascii_case("article")
                        || r.eq_ignore_ascii_case("complementary")
                        || r.eq_ignore_ascii_case("main")
                        || r.eq_ignore_ascii_case("navigation")
                        || r.eq_ignore_ascii_case("region")
                })
        })
    };
    let role = match local(dom, id)? {
        "a" | "area" => {
            if attr(dom, id, "href").is_some() {
                "link"
            } else {
                return None;
            }
        }
        "address" | "hgroup" => "group",
        "article" => "article",
        "aside" => "complementary",
        "blockquote" => "blockquote",
        "button" => "button",
        // Permission elements (WICG PEPC, tentative) are buttons to assistive technology (WPT
        // html/semantics/permission-element/roles).
        "geolocation" | "install" | "usermedia" | "camera" | "microphone" => "button",
        "caption" => "caption",
        "code" => "code",
        "datalist" => "listbox",
        "dd" => "definition",
        "del" => "deletion",
        "details" => "group",
        "dfn" | "dt" => "term",
        "dialog" => "dialog",
        "em" => "emphasis",
        "fieldset" => "group",
        "figure" => "figure",
        // Playwright's kImplicitRoleByTagName: SVG is an img.
        "svg" => "img",
        "footer" if in_sectioning() => return None,
        "footer" => "contentinfo",
        "form" if has_explicit_name(dom, id) => "form",
        "form" => return None,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
        "header" if in_sectioning() => return None,
        "header" => "banner",
        "hr" => "separator",
        "html" => "document",
        "img" => {
            let el = dom.element(id).ok()?;
            let has_nonempty_label = aria_attr(dom, id, "aria-label").is_some_and(|v| !v.trim().is_empty());
            let doc = dom.root_node(id, true).unwrap_or(id);
            let has_valid_labelledby = aria_attr(dom, id, "aria-labelledby").is_some()
                && id_refs(dom, doc, id, "aria-labelledby").is_some_and(|refs| {
                    refs.iter().any(|r| {
                        !text_of(dom, *r).trim().is_empty()
                            || aria_attr(dom, *r, "aria-label").is_some_and(|l| !l.trim().is_empty())
                    })
                });
            let other_global_aria = el.attrs.iter().any(|a| {
                let n = &*a.name.local;
                n.starts_with("aria-") && n != "aria-label" && n != "aria-labelledby"
            });
            let has_aria_name_or_state = has_nonempty_label || has_valid_labelledby || other_global_aria;
            let blank_alt = attr(dom, id, "alt").is_some_and(|a| a.trim().is_empty());
            let missing_alt_and_media = attr(dom, id, "alt").is_none()
                && attr(dom, id, "src").is_none_or(|s| s.trim().is_empty())
                && attr(dom, id, "srcset").is_none_or(|s| s.trim().is_empty())
                && attr(dom, id, "title").is_none_or(|t| t.trim().is_empty());
            if (blank_alt || missing_alt_and_media)
                && !has_aria_name_or_state
                && attr(dom, id, "tabindex").is_none()
            {
                "presentation"
            } else {
                "img"
            }
        }
        "input" => {
            let raw = attr(dom, id, "type").unwrap_or("");
            if raw.eq_ignore_ascii_case("search") {
                if attr(dom, id, "list").is_some() { "combobox" } else { "searchbox" }
            } else if raw.is_empty()
                || raw.eq_ignore_ascii_case("text")
                || raw.eq_ignore_ascii_case("email")
                || raw.eq_ignore_ascii_case("tel")
                || raw.eq_ignore_ascii_case("url")
            {
                let doc = dom.root_node(id, true).unwrap_or(id);
                let list = id_refs(dom, doc, id, "list").and_then(|l| l.first().copied());
                if list.is_some_and(|l| local(dom, l) == Some("datalist")) {
                    "combobox"
                } else {
                    "textbox"
                }
            } else if raw.eq_ignore_ascii_case("hidden")
                || raw.eq_ignore_ascii_case("color")
                || raw.eq_ignore_ascii_case("date")
                || raw.eq_ignore_ascii_case("datetime-local")
                || raw.eq_ignore_ascii_case("month")
                || raw.eq_ignore_ascii_case("time")
                || raw.eq_ignore_ascii_case("week")
            {
                return None;
            } else if raw.eq_ignore_ascii_case("button")
                || raw.eq_ignore_ascii_case("submit")
                || raw.eq_ignore_ascii_case("reset")
                || raw.eq_ignore_ascii_case("image")
                || raw.eq_ignore_ascii_case("file")
            {
                // Playwright: "All browsers report it as a button" (named "Choose File").
                "button"
            } else if raw.eq_ignore_ascii_case("checkbox") {
                if attr(dom, id, "switch").is_some() { "switch" } else { "checkbox" }
            } else if raw.eq_ignore_ascii_case("radio") {
                "radio"
            } else if raw.eq_ignore_ascii_case("range") {
                "slider"
            } else if raw.eq_ignore_ascii_case("number") {
                "spinbutton"
            } else {
                "textbox"
            }
        }
        "ins" => "insertion",
        "li" => {
            let in_list = self_and_ancestors(dom, id).skip(1).any(|a| {
                matches!(local(dom, a), Some("ul" | "ol" | "menu"))
                    || aria_attr(dom, a, "role").is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "list"))
            });
            let owned_by_list = if !in_list && attr(dom, id, "id").is_some() {
                let root = dom.root_node(id, true).unwrap_or(id);
                elements(dom, root).any(|el| {
                    aria_attr(dom, el, "aria-owns").is_some()
                        && (matches!(local(dom, el), Some("ul" | "ol" | "menu"))
                            || aria_attr(dom, el, "role").is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "list")))
                        && id_refs(dom, root, el, "aria-owns").is_some_and(|refs| refs.contains(&id))
                })
            } else {
                false
            };
            if in_list || owned_by_list { "listitem" } else { return None }
        }
        "main" => "main",
        "mark" => "mark",
        "math" => "math",
        "menu" | "ol" | "ul" => "list",
        "menubar" => if dom.is_menu_tree_violating(id) { "list" } else { "menubar" },
        "menulist" => if dom.is_menu_tree_violating(id) { "list" } else { "menu" },
        "menuitem" => if dom.is_menu_tree_violating(id) { "listitem" } else { "menuitem" },
        "menuitemcheckbox" => if dom.is_menu_tree_violating(id) { "checkbox" } else { "menuitemcheckbox" },
        "menuitemradio" => if dom.is_menu_tree_violating(id) { "radio" } else { "menuitemradio" },
        "meter" => "meter",
        "nav" => "navigation",
        "optgroup" => "group",
        "option" => "option",
        "output" => "status",
        "p" => "paragraph",
        "progress" => "progressbar",
        "section" if has_explicit_name(dom, id) => "region",
        "section" => return None,
        "search" => "search",
        "select" => {
            let sized = attr(dom, id, "size").is_some_and(|s| s.trim().parse::<u32>().is_ok_and(|n| n > 1));
            if attr(dom, id, "multiple").is_some() || sized {
                "listbox"
            } else {
                "combobox"
            }
        }
        "strong" => "strong",
        "sub" => "subscript",
        "sup" => "superscript",
        "table" => "table",
        "tbody" | "tfoot" | "thead" => "rowgroup",
        "td" => {
            let table = self_and_ancestors(dom, id).find(|a| local(dom, *a) == Some("table"));
            let is_grid = table
                .and_then(|t| attr(dom, t, "role"))
                .is_some_and(|r| r.eq_ignore_ascii_case("grid") || r.eq_ignore_ascii_case("treegrid"));
            if is_grid {
                "gridcell"
            } else {
                "cell"
            }
        }
        "textarea" => "textbox",
        "th" => {
            let scope = attr(dom, id, "scope");
            if scope.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("row") || s.eq_ignore_ascii_case("rowgroup")) {
                "rowheader"
            } else if scope.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("col") || s.eq_ignore_ascii_case("colgroup")) {
                "columnheader"
            } else {
                let has_td_sibling = dom.parent(id).ok().flatten().is_some_and(|tr| {
                    dom.children(tr).ok().into_iter().flatten().any(|c| local(dom, c) == Some("td"))
                });
                if has_td_sibling { "rowheader" } else { "columnheader" }
            }
        }
        "time" => "time",
        "tr" => "row",
        _ if dom.has_submit_behavior(id) => "button",
        _ => return None,
    };
    Some(role)
}

/// Playwright's `allowsNameFromContent`: roles always named from content,
/// and (for descendants of the named element) the generic ones Chromium
/// reads through.
fn allows_name_from_content(role: &str, descendant: bool) -> bool {
    let always = matches!(
        role,
        "button"
            | "cell"
            | "checkbox"
            | "columnheader"
            | "gridcell"
            | "heading"
            | "link"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "option"
            | "radio"
            | "row"
            | "rowheader"
            | "switch"
            | "tab"
            | "tooltip"
            | "treeitem"
    );
    always
        || (descendant
            && matches!(
                role,
                "" | "caption"
                    | "code"
                    | "contentinfo"
                    | "definition"
                    | "deletion"
                    | "emphasis"
                    | "generic"
                    | "group"
                    | "insertion"
                    | "list"
                    | "listitem"
                    | "mark"
                    | "none"
                    | "paragraph"
                    | "presentation"
                    | "region"
                    | "row"
                    | "rowgroup"
                    | "section"
                    | "strong"
                    | "subscript"
                    | "superscript"
                    | "table"
                    | "term"
                    | "time"
            ))
}

/// The `<label>`s of a form control in tree order, delegating to `Dom::labels`
/// (which uses `ScopeIndex::labels_for` in O(1)).
pub(super) fn labels(dom: &Dom, _doc: NodeId, id: NodeId) -> Vec<NodeId> {
    dom.labels(id).unwrap_or_default()
}

/// Playwright's `isElementHiddenForAria`: scripts and templates, elements
/// not rendered (`display:none`, `visibility:hidden`), light-DOM children of
/// a shadow host assigned to no slot, and anything inside an
/// `aria-hidden="true"` or `inert` subtree. `ancestors` walks up (through
/// shadow hosts) for the subtree rules; a descendant traversal has already
/// passed its parents.
pub(super) fn hidden_for_aria(dom: &Dom, layout: &Layout, id: NodeId, ancestors: bool) -> bool {
    if matches!(local(dom, id), Some("style" | "script" | "noscript" | "template")) {
        return true;
    }
    let style = layout.style();
    let select = (local(dom, id) == Some("option"))
        .then(|| self_and_ancestors(dom, id).find(|a| local(dom, *a) == Some("select")));
    if let Some(Some(select)) = select {
        // Playwright's `isOptionInsideSelect` skips only the box and
        // visibility check (an option of a drop-down select has no box):
        // its own `display: none` (the `hidden` attribute, author CSS) or an
        // ancestor's still hides it.
        if style.has_display_none(dom, id) {
            return true;
        }
        // Up the tree only display:none counts (belongsToDisplayNoneOrAriaHidden),
        // not whether the select itself has a box.
        let _ = select;
        if ancestors && aria_ancestors(dom, id).skip(1).any(|a| style.has_display_none(dom, a)) {
            return true;
        }
    } else {
        // Chromium gives an optgroup of a drop-down <select> no box
        // (`checkVisibility()` is false), and Playwright has no exception
        // for it: it and its options are left out.
        if local(dom, id) == Some("optgroup") && closed_select(dom, id) {
            return true;
        }
        let area_in_map = (local(dom, id) == Some("area"))
            .then(|| self_and_ancestors(dom, id).skip(1).find(|a| local(dom, *a) == Some("map")))
            .flatten();
        if let Some(map) = area_in_map {
            if attr(dom, id, "hidden").is_some()
                || (ancestors && !layout.is_visible(dom, map))
                || style.has_visibility_hidden_inherited(dom, id)
            {
                return true;
            }
        } else if ancestors {
            if !layout.is_visible(dom, id) {
                return true;
            }
            if style.has_visibility_hidden_inherited(dom, id) {
                return true;
            }
        } else {
            if style.has_display_none(dom, id) {
                return true;
            }
            if style.has_visibility_hidden_inherited(dom, id) {
                return true;
            }
        }
    }
    // No `inert` rule: Playwright's isElementHiddenForAria has none, and
    // `checkVisibility()` ignores inert, so getByRole finds inert content.
    let hidden = |n: NodeId| aria_true(dom, n, "aria-hidden") || non_slotted(dom, n);
    if ancestors {
        aria_ancestors(dom, id).any(hidden)
    } else {
        hidden(id)
    }
}

/// A light-DOM child of a shadow host that no slot shows
/// (Playwright's `belongsToDisplayNoneOrAriaHiddenOrNonSlotted`).
fn non_slotted(dom: &Dom, id: NodeId) -> bool {
    dom.parent_element(id).ok().flatten().is_some_and(|p| dom.shadow_root(p).ok().flatten().is_some())
        && dom.assigned_slot(id).ok().flatten().is_none()
}

/// An `<optgroup>` of a drop-down (combobox) `<select>`.
fn closed_select(dom: &Dom, id: NodeId) -> bool {
    self_and_ancestors(dom, id).find(|a| local(dom, *a) == Some("select")).is_some_and(|s| {
        let sized = attr(dom, s, "size").is_some_and(|v| v.trim().parse::<u32>().is_ok_and(|n| n > 1));
        attr(dom, s, "multiple").is_none() && !sized
    })
}

/// `id` and its ancestors, crossing from a shadow root to its host
/// (Playwright's `parentElementOrShadowHost`).
fn aria_ancestors(dom: &Dom, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(id), move |n| {
        let p = dom.parent(*n).ok().flatten()?;
        if dom.element(p).is_ok() {
            Some(p)
        } else {
            dom.fragment_host(p).ok().flatten().filter(|_| dom.is_shadow_root(p).unwrap_or(false))
        }
    })
}

/// How the element being named relates to the one whose text alternative
/// is computed (Playwright's `embeddedInTargetElement`).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Target {
    #[default]
    Other,
    Own,
    Descendant,
}

/// Traversal state of accname (Playwright's `AccessibleNameOptions`).
#[derive(Clone, Copy, Default)]
struct NameOpts {
    target: Target,
    /// Inside an `aria-labelledby` reference (the reference itself).
    labelledby: Option<NodeId>,
    /// Inside a `<label>` (the label itself).
    label: Option<NodeId>,
    /// Inside a native alternative (`<caption>`, `<legend>`, `<figcaption>`).
    native: bool,
    /// The reference being traversed is hidden: still read it (2A).
    allow_hidden: bool,
}

impl NameOpts {
    fn embedded(&self) -> bool {
        self.labelledby.is_some() || self.label.is_some() || self.native
    }
}

/// Fast non-cryptographic hasher for NodeId sets during locator queries.
#[derive(Default)]
pub(crate) struct FxHasher(u64);

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517cc1b727220a95);
        }
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) type FxHashSet<T> = HashSet<T, std::hash::BuildHasherDefault<FxHasher>>;

/// Accessible name computation (accname 1.2 as Playwright's
/// `getTextAlternativeInternal` implements it).
struct Names<'a> {
    dom: &'a Dom,
    layout: &'a Layout,
    doc: NodeId,
    visited: RefCell<FxHashSet<NodeId>>,
    /// Whether any element may have a generated `::before` / `::after`
    /// (asked on first use, once per [`PseudoContent`] scope: `false` skips
    /// the per-element lookups).
    pseudo_content: &'a PseudoContent,
    /// The name as Chromium's accessibility tree computes it (`ax_name_in`), not as Playwright does: only
    /// ASCII whitespace is white space (a no-break space belongs to the name), whitespace-only text between
    /// inline elements is kept, and the native sources Chromium has beyond Playwright's apply.
    chrome: bool,
    aria_owns: &'a AriaOwnsCache,
}

impl Names<'_> {
    /// Whether `s` is empty for naming: no characters but white space (HTML's ASCII white space for Chromium).
    fn blank(&self, s: &str) -> bool {
        if self.chrome {
            s.trim_matches(|c: char| c.is_ascii_whitespace()).is_empty()
        } else {
            s.trim().is_empty()
        }
    }

    /// Playwright's `getPseudoContent` of `id`'s `pseudo`; "" without a
    /// generated one.
    fn pseudo_content(&self, id: NodeId, pseudo: &pyro_dom::stylo::PseudoElement) -> String {
        let any = *self.pseudo_content.get_or_init(|| self.layout.style().may_have_generated_before_after(self.dom));
        if !any {
            return String::new();
        }
        self.layout.pseudo_name_content(self.dom, id, pseudo, self.chrome)
    }

    fn alternative(&self, id: NodeId, opts: NameOpts) -> String {
        let dom = self.dom;
        if self.visited.borrow().contains(&id) {
            return String::new();
        }
        let child_opts =
            NameOpts { target: if opts.target == Target::Own { Target::Descendant } else { opts.target }, ..opts };
        // 2A: hidden, not referenced.
        if hidden_for_aria(dom, self.layout, id, opts.target != Target::Descendant && !opts.embedded())
            && !opts.allow_hidden
            || matches!(local(dom, id), Some("style" | "script" | "noscript" | "template"))
        {
            self.visited.borrow_mut().insert(id);
            let style = self.layout.style();
            let only_visibility_hidden = !opts.allow_hidden
                && style.has_visibility_hidden_inherited(dom, id)
                && !style.has_display_none(dom, id)
                && !aria_true(dom, id, "aria-hidden")
                && !non_slotted(dom, id)
                && !matches!(local(dom, id), Some("style" | "script" | "noscript" | "template"))
                && !(local(dom, id) == Some("optgroup") && closed_select(dom, id));
            if only_visibility_hidden {
                // AccName 2A: a `visibility: hidden` element hides its own text,
                // but a descendant with `visibility: visible` still contributes.
                let mut parts = Vec::new();
                for child in dom.children(id).ok().into_iter().flatten() {
                    if dom.node_type(child).ok() == Some(pyro_dom::NodeType::Element) {
                        let s = self.alternative(child, child_opts);
                        if !self.blank(&s) {
                            parts.push(s);
                        }
                    }
                }
                return parts.join(" ");
            }
            return String::new();
        }
        // Playwright's `getAriaLabelledByElements`: no resolvable IDREF is no
        // labelledby at all.
        let labelledby = id_refs(dom, self.doc, id, "aria-labelledby").filter(|r| !r.is_empty());
        // 2B: labelledby.
        if opts.labelledby.is_none() {
            if let Some(refs) = &labelledby {
                let parts: Vec<String> = refs
                    .iter()
                    .map(|r| {
                        let o = NameOpts {
                            labelledby: Some(*r),
                            allow_hidden: hidden_for_aria(dom, self.layout, *r, true),
                            ..NameOpts::default()
                        };
                        self.alternative(*r, o)
                    })
                    .collect();
                let name = parts.join(" ");
                if !self.blank(&name) {
                    return name;
                }
            }
        }
        let role = role_of_str(dom, id).unwrap_or("");
        let tag = local(dom, id).unwrap_or("");
        // 2C: an embedded control contributes its value (not the control
        // whose own label or reference this is).
        if opts.label.is_some() || opts.labelledby.is_some() || opts.target == Target::Descendant {
            let own_label = opts.label.is_some_and(|l| labels(dom, self.doc, id).contains(&l));
            let own_ref = opts.labelledby.is_some_and(|r| labelledby.as_ref().is_some_and(|refs| refs.contains(&r)));
            if !own_label && !own_ref {
                match role {
                    "textbox" | "searchbox" => {
                        self.visited.borrow_mut().insert(id);
                        return match tag {
                            "input" | "textarea" => dom.value(id).unwrap_or_default(),
                            _ => text_of(dom, id),
                        };
                    }
                    "combobox" | "listbox" => {
                        self.visited.borrow_mut().insert(id);
                        let selected = if tag == "select" {
                            let mut s = dom.selected_options(id).unwrap_or_default();
                            if s.is_empty() {
                                s.extend(elements(dom, id).find(|o| local(dom, *o) == Some("option")));
                            }
                            s
                        } else {
                            let listbox = if role == "combobox" {
                                self.aria_owned(id).into_iter().find(|l| role_of_str(dom, *l) == Some("listbox"))
                            } else {
                                Some(id)
                            };
                            listbox
                                .map(|l| {
                                    self.aria_owned(l)
                                        .into_iter()
                                        .filter(|o| {
                                            attr(dom, *o, "aria-selected") == Some("true")
                                                && role_of_str(dom, *o) == Some("option")
                                        })
                                        .collect()
                                })
                                .unwrap_or_default()
                        };
                        if selected.is_empty() && tag == "input" {
                            return dom.value(id).unwrap_or_default();
                        }
                        // An ARIA combobox that is not an input shows its text as the value (Chromium).
                        if selected.is_empty() && self.chrome && tag != "select" {
                            return text_of(dom, id);
                        }
                        let parts: Vec<String> =
                            selected.into_iter().map(|o| self.alternative(o, child_opts)).collect();
                        return parts.join(" ");
                    }
                    "progressbar" | "scrollbar" | "slider" | "spinbutton" | "meter" => {
                        self.visited.borrow_mut().insert(id);
                        if let Some(v) = attr(dom, id, "aria-valuetext").or_else(|| attr(dom, id, "aria-valuenow")) {
                            return v.to_owned();
                        }
                        if tag == "input" {
                            return dom.value(id).unwrap_or_default();
                        }
                        return attr(dom, id, "value").unwrap_or_default().to_owned();
                    }
                    "menu" => {
                        self.visited.borrow_mut().insert(id);
                        return String::new();
                    }
                    _ => {}
                }
            }
        }
        // 2D: aria-label.
        // (A `<slot>` shows its content: Chromium takes no name from an `aria-label` on it.)
        if let Some(label) = aria_attr(dom, id, "aria-label").filter(|l| !self.blank(l) && !(self.chrome && tag == "slot")) {
            self.visited.borrow_mut().insert(id);
            return label.to_owned();
        }
        // 2E: native text alternatives. A form control is visited before its
        // labels are read, as in Playwright, so a label wrapping it does not
        // read the control's own placeholder or title into its name.
        if matches!(tag, "input" | "textarea" | "select" | "button" | "output") {
            self.visited.borrow_mut().insert(id);
        }
        if !matches!(role, "presentation" | "none") {
            if let Some(name) = self.native_alternative(id, tag, labelledby.is_some(), opts, child_opts) {
                self.visited.borrow_mut().insert(id);
                return name;
            }
        }
        // 2F, 2H: content (Chromium does not name <tr>/<td>/<th> from cell text on the node itself).
        let summary = tag == "summary" && !matches!(role, "presentation" | "none");
        let skip_table_cell_content = self.chrome && opts.target == Target::Own && matches!(tag, "tr" | "td" | "th");
        if !skip_table_cell_content && (allows_name_from_content(role, opts.target == Target::Descendant) || summary || opts.embedded()) {
            self.visited.borrow_mut().insert(id);
            // The targets of the host's `aria-actions` are its actions, not part of its name.
            if self.chrome {
                let doc = self.doc;
                for target in id_refs(dom, doc, id, "aria-actions").unwrap_or_default() {
                    self.visited.borrow_mut().insert(target);
                }
            }
            let name = self.inner_text(id, child_opts);
            // Chromium keeps the white space a descendant contributes (`button<span> </span>label`).
            let empty = if self.chrome && opts.target == Target::Descendant { name.is_empty() } else { self.blank(&name) };
            if !empty {
                return name;
            }
        }
        // 2I: title.
        self.visited.borrow_mut().insert(id);
        // AccName 1.3 #comp_name_from_heading: `alertdialog`, `article`, `dialog`
        // fall back to the first visible `heading` descendant in DFS order.
        if self.chrome
            && opts.target == Target::Own
            && matches!(role, "alertdialog" | "article" | "dialog")
        {
            if let Some(name) = self.name_from_heading(id, opts) {
                return name;
            }
        }
        if !matches!(role, "presentation" | "none") || tag == "iframe" {
            if let Some(title) = attr(dom, id, "title").filter(|t| !self.blank(t)) {
                return title.to_owned();
            }
        }
        String::new()
    }

    /// Step 2E for the HTML elements with their own naming rules; `None`
    /// falls through to content and title.
    fn native_alternative(
        &self,
        id: NodeId,
        tag: &str,
        has_labelledby: bool,
        opts: NameOpts,
        child_opts: NameOpts,
    ) -> Option<String> {
        let dom = self.dom;
        let attr_text = |name: &str| attr(dom, id, name).filter(|v| !self.blank(v)).map(str::to_owned);
        let from_labels = || {
            let parts: Vec<String> = labels(dom, self.doc, id)
                .into_iter()
                .filter(|l| !self.chrome || !hidden_for_aria(dom, self.layout, *l, true))
                .map(|l| {
                    let o = NameOpts {
                        label: Some(l),
                        allow_hidden: !self.chrome && hidden_for_aria(dom, self.layout, l, true),
                        ..NameOpts::default()
                    };
                    self.alternative(l, o)
                })
                .filter(|s| !s.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        };
        let child_named = |child: &str| {
            let c = dom
                .children(id)
                .into_iter()
                .flatten()
                .find(|c| local(dom, *c) == Some(child) && (!self.chrome || !hidden_for_aria(dom, self.layout, *c, true)))?;
            let o = NameOpts { native: true, allow_hidden: !self.chrome && hidden_for_aria(dom, self.layout, c, true), ..child_opts };
            let name = self.alternative(c, o);
            (!self.blank(&name)).then_some(name)
        };
        match tag {
            "input" => {
                let ty = attr(dom, id, "type").unwrap_or("").to_ascii_lowercase();
                match ty.as_str() {
                    "button" | "submit" | "reset" => {
                        // Chromium names a button input from its labels before its value.
                        if self.chrome && opts.labelledby.is_none() {
                            if let Some(name) = from_labels() {
                                return Some(name);
                            }
                        }
                        return Some(attr_text("value").unwrap_or_else(|| match ty.as_str() {
                            "submit" => "Submit".into(),
                            "reset" => "Reset".into(),
                            _ => attr_text("title").unwrap_or_default(),
                        }));
                    }
                    "image" => {
                        if opts.labelledby.is_none() {
                            if let Some(name) = from_labels() {
                                return Some(name);
                            }
                        }
                        return Some(
                            attr_text("alt")
                                .or_else(|| (self.chrome && attr(dom, id, "alt") == Some("")).then(String::new))
                                .or_else(|| attr_text("title"))
                                .unwrap_or_else(|| "Submit".into()),
                        );
                    }
                    // Playwright's file input: its labels, else the button's text.
                    "file" => {
                        if opts.labelledby.is_none() {
                            if let Some(name) = from_labels() {
                                return Some(name);
                            }
                        }
                        return Some(if self.chrome {
                            attr_text("title").unwrap_or_default()
                        } else {
                            "Choose File".into()
                        });
                    }
                    _ => {}
                }
                if has_labelledby {
                    return None;
                }
                if let Some(name) = from_labels() {
                    return Some(name);
                }
                // Chromium also names a number input from its placeholder, and falls back to `aria-placeholder`.
                let placeholder = matches!(ty.as_str(), "text" | "password" | "search" | "tel" | "email" | "url" | "")
                    || self.chrome && ty == "number";
                Some(
                    attr_text("title")
                        .or_else(|| placeholder.then(|| attr_text("placeholder")).flatten())
                        .or_else(|| (self.chrome && placeholder).then(|| attr_text("aria-placeholder")).flatten())
                        .unwrap_or_default(),
                )
            }
            "button" if !has_labelledby => from_labels(),
            "output" if !has_labelledby => Some(from_labels().or_else(|| attr_text("title")).unwrap_or_default()),
            "textarea" if !has_labelledby => Some(
                from_labels()
                    .or_else(|| attr_text("title"))
                    .or_else(|| attr_text("placeholder"))
                    .or_else(|| self.chrome.then(|| attr_text("aria-placeholder")).flatten())
                    .unwrap_or_default(),
            ),
            // Playwright has no branch for <meter> / <progress>: their labels
            // never name them; they fall through to content and title.
            // Chromium's AX tree (`self.chrome`) names labelable <meter>/<progress>
            // from their associated <label>s.
            "meter" | "progress" if self.chrome && !has_labelledby => {
                if let Some(name) = from_labels() {
                    return Some(name);
                }
                None
            }
            "select" if !has_labelledby => Some(from_labels().or_else(|| attr_text("title")).unwrap_or_default()),
            "fieldset" if !has_labelledby => {
                Some(child_named("legend").or_else(|| attr_text("title")).unwrap_or_default())
            }
            "figure" if !has_labelledby => {
                let caption = if self.chrome { None } else { child_named("figcaption") };
                Some(caption.or_else(|| attr_text("title")).unwrap_or_default())
            }
            // `alt=""` is an explicit empty name that a `title` does not replace (Chromium).
            "img" => {
                if let Some(alt) = attr_text("alt") {
                    return Some(alt);
                }
                if self.chrome && attr(dom, id, "alt") == Some("") {
                    return Some(String::new());
                }
                if let Some(t) = attr_text("title") {
                    return Some(t);
                }
                if self.chrome && attr(dom, id, "alt").is_none() {
                    if let Ok(Some(fig)) = dom.parent_element(id) {
                        if local(dom, fig) == Some("figure") {
                            let mut figcaption = None;
                            let mut sole_img = true;
                            for c in dom.children(fig).into_iter().flatten() {
                                if c == id {
                                    continue;
                                }
                                if local(dom, c) == Some("figcaption") && figcaption.is_none() {
                                    figcaption = Some(c);
                                } else if matches!(dom.node(c).map(|n| &n.kind), Ok(NodeKind::Text(t) | NodeKind::CData(t)) if t.trim().is_empty())
                                    || matches!(dom.node(c).map(|n| &n.kind), Ok(NodeKind::Comment(_)))
                                {
                                    continue;
                                } else {
                                    sole_img = false;
                                    break;
                                }
                            }
                            if sole_img {
                                if let Some(fc) = figcaption {
                                    let o = NameOpts { native: true, ..child_opts };
                                    let name = self.alternative(fc, o);
                                    if !self.blank(&name) {
                                        return Some(name);
                                    }
                                }
                            }
                        }
                    }
                }
                None
            }
            "table" => child_named("caption").or_else(|| attr_text("summary")),
            "area" => Some(
                attr_text("alt")
                    .or_else(|| (self.chrome && attr(dom, id, "alt") == Some("")).then(String::new))
                    .or_else(|| attr_text("title"))
                    .unwrap_or_default(),
            ),
            _ => {
                let svg = dom.element(id).ok().is_some_and(|e| e.namespace() == "http://www.w3.org/2000/svg");
                if svg {
                    let title = dom
                        .children(id)
                        .into_iter()
                        .flatten()
                        .find(|c| dom.element(*c).ok().is_some_and(|e| &*e.name.local == "title"));
                    if let Some(title) = title {
                        return Some(text_of(dom, title));
                    }
                    // Chromium: an `xlink:title` (a `title` attribute in the XLink namespace) on a link names it.
                    if self.chrome {
                        let xlink_title = dom.element(id).ok().and_then(|e| {
                            e.attrs.iter().find(|a| &*a.name.local == "title" && !a.value.trim().is_empty()).map(|a| (*a.value).to_owned())
                        });
                        if xlink_title.is_some() {
                            return xlink_title;
                        }
                    }
                    return None;
                }
                None
            }
        }
    }

    /// Playwright's `queryInAriaOwned(el, '*')`: the descendants of `id` and
    /// the elements it `aria-owns` (with theirs).
    fn aria_owned(&self, id: NodeId) -> Vec<NodeId> {
        let dom = self.dom;
        let mut out: Vec<NodeId> = elements(dom, id).skip(1).collect();
        for owned in id_refs(dom, self.doc, id, "aria-owns").unwrap_or_default() {
            out.extend(elements(dom, owned));
        }
        out
    }

    /// The children of `id` in the flat tree (Chromium names shadow content as it renders): an open shadow root
    /// replaces its host's children, a `<slot>` shows the nodes assigned to it, or its own children as the
    /// fallback, with `aria-owns` relocations applied.
    fn aria_owns_map(&self) -> &(HashMap<NodeId, Vec<NodeId>, std::hash::BuildHasherDefault<FxHasher>>, FxHashSet<NodeId>) {
        self.aria_owns.get_or_init(|| {
            let mut owns: HashMap<NodeId, Vec<NodeId>, std::hash::BuildHasherDefault<FxHasher>> = Default::default();
            let mut relocated = FxHashSet::default();
            let style = self.layout.style();
            for owner in elements(self.dom, self.doc) {
                if aria_attr(self.dom, owner, "aria-owns").is_none() {
                    continue;
                }
                if hidden_for_aria(self.dom, self.layout, owner, true) {
                    continue;
                }
                for target in id_refs(self.dom, self.doc, owner, "aria-owns").unwrap_or_default() {
                    if target == owner || self_and_ancestors(self.dom, owner).any(|a| a == target) {
                        continue;
                    }
                    let hidden_all = self_and_ancestors(self.dom, target).any(|a| style.has_display_none(self.dom, a))
                        || style.has_visibility_hidden_inherited(self.dom, target);
                    if hidden_all {
                        continue;
                    }
                    if relocated.insert(target) {
                        owns.entry(owner).or_default().push(target);
                    }
                }
            }
            (owns, relocated)
        })
    }

    fn flat_children(&self, id: NodeId) -> Vec<NodeId> {
        let dom = self.dom;
        let mut kids = if let Some(sr) = open_shadow_root(dom, id) {
            dom.children(sr).into_iter().flatten().collect()
        } else if local(dom, id) == Some("slot") {
            let assigned = dom.assigned_nodes(id, false).unwrap_or_default();
            if !assigned.is_empty() { assigned } else { dom.children(id).into_iter().flatten().collect() }
        } else {
            dom.children(id).into_iter().flatten().collect()
        };
        let (owns, relocated) = self.aria_owns_map();
        if !relocated.is_empty() {
            kids.retain(|c| !relocated.contains(c));
        }
        if let Some(owned) = owns.get(&id) {
            kids.extend(owned.iter().copied());
        }
        kids
    }

    /// Playwright's `innerAccumulatedElementText`: child text with a space
    /// around every child that is not `display:inline` (and `<br>`).
    fn inner_text(&self, id: NodeId, opts: NameOpts) -> String {
        let dom = self.dom;
        // Generated `::marker` / `::before` / `::after` text counts (Playwright's
        // `getPseudoContent`); the element's own `content` alternative text
        // replaces its children.
        let mut out = if self.chrome
            && role_of_str(dom, id) == Some("listitem")
            && self.layout.computed_style_value(dom, id, "display").contains("list-item")
        {
            self.layout.pseudo_name_content(dom, id, &pyro_dom::stylo::PseudoElement::Marker, true)
        } else {
            String::new()
        };
        out.push_str(&self.pseudo_content(id, &pyro_dom::stylo::PseudoElement::Before));
        if let Some(content) = self.layout.style().css_content(dom, id, None) {
            out.push_str(&content);
            out.push_str(&self.pseudo_content(id, &pyro_dom::stylo::PseudoElement::After));
            return out;
        }
        let style = self.layout.style();
        let transform = if self.chrome {
            style.text_transform(dom, id)
        } else {
            pyro_dom::style::TextTransform::None
        };
        let mut visit_child = |c: NodeId| match dom.node(c).map(|n| &n.kind) {
            Ok(NodeKind::Text(t)) => {
                if transform == pyro_dom::style::TextTransform::None {
                    out.push_str(t);
                } else {
                    out.push_str(&apply_text_transform_enum(t, transform));
                }
            }
            Ok(NodeKind::Element(_)) => {
                if !opts.allow_hidden && aria_true(dom, c, "aria-hidden") {
                    return;
                }
                let token = self.alternative(c, opts);
                if !style.is_inline_display(dom, c) || local(dom, c) == Some("br") {
                    out.push(' ');
                    out.push_str(&token);
                    out.push(' ');
                } else {
                    out.push_str(&token);
                }
            }
            _ => {}
        };
        let simple_children = !self.chrome || {
            let (owns, relocated) = self.aria_owns_map();
            dom.shadow_root_count() == 0 && owns.is_empty() && relocated.is_empty()
        };
        if simple_children {
            for c in dom.children(id).into_iter().flatten() {
                visit_child(c);
            }
        } else {
            for c in self.flat_children(id) {
                visit_child(c);
            }
        }
        out.push_str(&self.pseudo_content(id, &pyro_dom::stylo::PseudoElement::After));
        out
    }

    /// AccName 1.3 `#comp_name_from_heading`: first non-hidden `heading`
    /// descendant in DFS order.
    fn name_from_heading(&self, root: NodeId, opts: NameOpts) -> Option<String> {
        let dom = self.dom;
        let mut stack: Vec<NodeId> = self.flat_children(root).into_iter().rev().collect();
        while let Some(c) = stack.pop() {
            if dom.node_type(c).ok() != Some(pyro_dom::NodeType::Element) {
                continue;
            }
            if hidden_for_aria(dom, self.layout, c, false) {
                continue;
            }
            if role_of_str(dom, c) == Some("heading") {
                let name = self.alternative(c, NameOpts { target: Target::Own, ..opts });
                if !self.blank(&name) {
                    return Some(name);
                }
            }
            stack.extend(self.flat_children(c).into_iter().rev());
        }
        None
    }
}

/// CSS `text-transform` of the computed value `transform` applied to rendered text (Chromium names an element
/// from the text as displayed): `uppercase`, `lowercase` or `capitalize` (the first letter of each word).
fn apply_text_transform_enum(text: &str, transform: pyro_dom::style::TextTransform) -> String {
    match transform {
        pyro_dom::style::TextTransform::Uppercase => text.to_uppercase(),
        pyro_dom::style::TextTransform::Lowercase => text.to_lowercase(),
        pyro_dom::style::TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut word_start = true;
            for ch in text.chars() {
                if word_start && ch.is_alphanumeric() {
                    out.extend(ch.to_uppercase());
                } else {
                    out.push(ch);
                }
                word_start = !ch.is_alphanumeric() && ch != '\'';
            }
            out
        }
        _ => text.to_owned(),
    }
}

/// Whether the document may have a generated `::before` / `::after`, asked
/// once for every name computed with it (one DOM state: no mutation between
/// the names).
pub(super) type PseudoContent = std::cell::OnceCell<bool>;

/// Shared document-wide `aria-owns` index (`owner -> children`, `relocated` set) cached
/// across multiple accessible name computations on one immutable DOM state.
pub(super) type AriaOwnsCache =
    std::cell::OnceCell<(HashMap<NodeId, Vec<NodeId>, std::hash::BuildHasherDefault<FxHasher>>, FxHashSet<NodeId>)>;

/// The accessible name of an element, whitespace-normalized.
pub(super) fn accessible_name(dom: &Dom, layout: &Layout, doc: NodeId, id: NodeId) -> String {
    accessible_name_in(dom, layout, doc, id, &PseudoContent::new())
}

/// Reusable visited-node set for accessible name computation across a tree walk.
pub(super) type NameVisited = RefCell<FxHashSet<NodeId>>;

/// Collapses runs of ASCII whitespace into single spaces and trims edges, without
/// allocating an intermediate `Vec`.
fn normalize_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut first = true;
    for word in s.split_ascii_whitespace() {
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(word);
    }
    out
}

/// [`accessible_name`] for one of many elements named in one DOM state,
/// sharing `pseudo_content`.
pub(super) fn accessible_name_in(
    dom: &Dom,
    layout: &Layout,
    doc: NodeId,
    id: NodeId,
    pseudo_content: &PseudoContent,
) -> String {
    let visited = RefCell::new(FxHashSet::default());
    name_in_with(dom, layout, doc, id, pseudo_content, &AriaOwnsCache::new(), &visited, false, false)
}

/// [`accessible_name_in`] sharing a prebuilt/lazy document `AriaOwnsCache` and
/// `visited` set across an ARIA tree walk.
pub(super) fn accessible_name_in_with_owns(
    dom: &Dom,
    layout: &Layout,
    doc: NodeId,
    id: NodeId,
    pseudo_content: &PseudoContent,
    aria_owns: &AriaOwnsCache,
    visited: &NameVisited,
    known_visible: bool,
) -> String {
    name_in_with(dom, layout, doc, id, pseudo_content, aria_owns, visited, false, known_visible)
}

/// [`accessible_name_in`] as Chromium's accessibility tree names the element (`Accessibility.getPartialAXTree`,
/// WebDriver's computed label): the name keeps no-break spaces (only ASCII white space collapses) and the
/// native sources Chromium has beyond Playwright's apply, sharing `aria_owns` and `visited` across an entire AX tree build.
pub(super) fn ax_name_with_owns(
    dom: &Dom,
    layout: &Layout,
    doc: NodeId,
    id: NodeId,
    pseudo_content: &PseudoContent,
    aria_owns: &AriaOwnsCache,
    visited: &NameVisited,
    known_visible: bool,
) -> String {
    name_in_with(dom, layout, doc, id, pseudo_content, aria_owns, visited, true, known_visible)
}

fn name_prohibited(role: Option<&str>, chrome: bool) -> bool {
    if chrome {
        return matches!(role, Some("presentation"));
    }
    matches!(role, Some("caption" | "code" | "definition" | "deletion" | "emphasis" | "generic" | "insertion" | "mark" | "paragraph" | "presentation" | "strong" | "subscript" | "suggestion" | "superscript" | "term" | "time"))
}

impl Names<'_> {
    fn name_for_with(&self, id: NodeId, role: Option<&str>, known_visible: bool, visited: &NameVisited) -> String {
        if name_prohibited(role, self.chrome) {
            return String::new();
        }
        // Fast path for simple leaf text elements (e.g. `<a>Home</a>`, `<td>42</td>`,
        // `<h1>Title</h1>`, `<li>Item</li>`) when already known visible and no
        // generated `::before`/`::after` exist.
        if known_visible {
            let dom = self.dom;
            let role_s = role.unwrap_or("");
            let tag = local(dom, id).unwrap_or("");
            if allows_name_from_content(role_s, false)
                && !matches!(tag, "input" | "textarea" | "select" | "output" | "fieldset" | "table" | "figure" | "img" | "area" | "svg" | "button")
                && !has_aria_labelledby(dom, id)
                && aria_attr(dom, id, "aria-label").is_none()
                && dom.shadow_root(id).ok().flatten().is_none()
                && aria_attr(dom, id, "aria-owns").is_none()
                && !*self.pseudo_content.get_or_init(|| self.layout.style().may_have_generated_before_after(dom))
                && (!self.chrome || self.layout.style().text_transform(dom, id) == pyro_dom::style::TextTransform::None)
            {
                let mut children = dom.children(id).into_iter().flatten();
                if let (Some(c), None) = (children.next(), children.next()) {
                    if let Ok(NodeKind::Text(t)) = dom.node(c).map(|n| &n.kind) {
                        if !t.trim().is_empty() {
                            return if self.chrome { normalize_ascii(t) } else { normalize(t) };
                        }
                    }
                }
            }
        }
        visited.borrow_mut().clear();
        // Temporarily swap the shared visited set into `self.visited` to reuse its capacity.
        let mut owned = visited.take();
        owned.clear();
        self.visited.replace(owned);
        let name = self.alternative(id, NameOpts { target: Target::Own, ..NameOpts::default() });
        visited.replace(self.visited.take());
        if self.chrome {
            normalize_ascii(&name)
        } else {
            normalize(&name)
        }
    }

    /// Compute accessible name for `id`, reusing `self.visited` across calls
    /// and fast-pathing simple leaf text elements without touching `visited`.
    fn name_for(&self, id: NodeId, role: Option<&str>, known_visible: bool) -> String {
        if name_prohibited(role, self.chrome) {
            return String::new();
        }
        if known_visible {
            let dom = self.dom;
            let role_s = role.unwrap_or("");
            let tag = local(dom, id).unwrap_or("");
            if allows_name_from_content(role_s, false)
                && !matches!(tag, "input" | "textarea" | "select" | "output" | "fieldset" | "table" | "figure" | "img" | "area" | "svg" | "button")
                && !has_aria_labelledby(dom, id)
                && aria_attr(dom, id, "aria-label").is_none()
                && dom.shadow_root(id).ok().flatten().is_none()
                && aria_attr(dom, id, "aria-owns").is_none()
                && !*self.pseudo_content.get_or_init(|| self.layout.style().may_have_generated_before_after(dom))
                && (!self.chrome || self.layout.style().text_transform(dom, id) == pyro_dom::style::TextTransform::None)
            {
                let mut children = dom.children(id).into_iter().flatten();
                if let (Some(c), None) = (children.next(), children.next()) {
                    if let Ok(NodeKind::Text(t)) = dom.node(c).map(|n| &n.kind) {
                        if !t.trim().is_empty() {
                            return if self.chrome { normalize_ascii(t) } else { normalize(t) };
                        }
                    }
                }
            }
        }
        self.visited.borrow_mut().clear();
        let name = self.alternative(id, NameOpts { target: Target::Own, ..NameOpts::default() });
        if self.chrome {
            normalize_ascii(&name)
        } else {
            normalize(&name)
        }
    }
}

fn name_in_with(
    dom: &Dom,
    layout: &Layout,
    doc: NodeId,
    id: NodeId,
    pseudo_content: &PseudoContent,
    aria_owns: &AriaOwnsCache,
    visited: &NameVisited,
    chrome: bool,
    known_visible: bool,
) -> String {
    let role = role_of_str(dom, id);
    if name_prohibited(role, chrome) {
        return String::new();
    }
    let names = Names { dom, layout, doc, visited: RefCell::new(FxHashSet::default()), pseudo_content, chrome, aria_owns };
    names.name_for_with(id, role, known_visible, visited)
}

/// Playwright's `shouldSkipForTextMatching`: script, noscript and style
/// elements and everything in `<head>` have no text for text matching.
fn skipped_for_text(dom: &Dom, id: NodeId) -> bool {
    matches!(local(dom, id), Some("script" | "noscript" | "style"))
        || self_and_ancestors(dom, id).any(|a| local(dom, a) == Some("head"))
}

/// Playwright's `elementText`: the element's full text (its text nodes and
/// its child elements' texts, skipped elements contributing nothing; an open
/// shadow root's text after the children; the value of an `<input>` button)
/// and the runs of its own text nodes (`immediate`:
/// `<span><span>|</span>TS-1</span>` has `["TS-1"]`).
#[derive(Clone, Default)]
struct ElementText {
    full: String,
    normalized: String,
    immediate: Vec<String>,
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

const LOCATOR_CACHE_CAP: usize = 32;

type LocatorStamp = (u64, (u64, u64, u32, u32), u64);

struct LocatorCacheEntry {
    hash: u64,
    base: NodeId,
    limit: Option<usize>,
    locator: Locator,
    result: Vec<NodeId>,
}

#[derive(Default)]
struct LocatorResultCache {
    stamp: LocatorStamp,
    entries: Vec<LocatorCacheEntry>,
}

thread_local! {
    static LOCATOR_RESULT_CACHE: RefCell<LocatorResultCache> = RefCell::new(LocatorResultCache::default());
}

pub(crate) fn forget_locator_cache() {
    LOCATOR_RESULT_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        cache.stamp = (0, (0, 0, 0, 0), 0);
        cache.entries.clear();
    });
}

#[inline]
fn locator_cache_stamp(page: &PageDom) -> LocatorStamp {
    let dom = page.dom.borrow();
    let (obs, scroll) = page.layout().observation_stamp(&dom);
    (page.id(), obs, scroll)
}

fn hash_opt_value<H: std::hash::Hasher>(val: &Option<Value>, state: &mut H) {
    use std::hash::Hash;
    match val {
        None => 0u8.hash(state),
        Some(Value::Null) => 1u8.hash(state),
        Some(Value::Bool(b)) => {
            2u8.hash(state);
            b.hash(state);
        }
        Some(Value::String(s)) => {
            3u8.hash(state);
            s.hash(state);
        }
        Some(other) => {
            4u8.hash(state);
            other.to_string().hash(state);
        }
    }
}

#[derive(Default)]
struct TextCache {
    entries: FxHashMap<NodeId, Rc<ElementText>>,
    need_immediate: bool,
}

impl TextCache {
    fn new(need_immediate: bool) -> Self {
        Self { entries: FxHashMap::default(), need_immediate }
    }

    fn get(&mut self, dom: &Dom, id: NodeId) -> Rc<ElementText> {
        if let Some(t) = self.entries.get(&id) {
            return t.clone();
        }
        let mut value = ElementText::default();
        let is_element = dom.element(id).is_ok();
        if !(is_element && skipped_for_text(dom, id)) {
            let input_button = local(dom, id) == Some("input")
                && matches!(
                    dom.input_type(id),
                    Ok(pyro_dom::forms::InputType::Submit
                        | pyro_dom::forms::InputType::Button
                        | pyro_dom::forms::InputType::Reset)
                );
            if input_button {
                let v = dom.value(id).unwrap_or_default();
                if self.need_immediate {
                    value.immediate = vec![v.clone()];
                }
                value.full = v;
            } else {
                let mut run = String::new();
                for c in dom.children(id).into_iter().flatten() {
                    match dom.node(c).map(|n| &n.kind) {
                        Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                            value.full.push_str(t);
                            if self.need_immediate {
                                run.push_str(t);
                            }
                        }
                        Ok(NodeKind::Comment(_)) => {}
                        Ok(kind) => {
                            let element = matches!(kind, NodeKind::Element(_));
                            if self.need_immediate && !run.is_empty() {
                                value.immediate.push(std::mem::take(&mut run));
                            }
                            if element {
                                let child = self.get(dom, c);
                                value.full.push_str(&child.full);
                            }
                        }
                        Err(_) => {}
                    }
                }
                if self.need_immediate && !run.is_empty() {
                    value.immediate.push(run);
                }
                if is_element {
                    if let Some(sr) = open_shadow_root(dom, id) {
                        let shadow = self.get(dom, sr);
                        value.full.push_str(&shadow.full);
                    }
                }
            }
            normalize_into(&value.full, &mut value.normalized);
        }
        let value = Rc::new(value);
        self.entries.insert(id, value.clone());
        value
    }
}

/// Zero-allocation ASCII case-insensitive substring check (`needle` is already lowercase ASCII).
#[inline]
fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    if nb.len() > hb.len() {
        return false;
    }
    let first = nb[0];
    let end = hb.len() - nb.len();
    let mut i = 0;
    while i <= end {
        if hb[i].to_ascii_lowercase() == first
            && hb[i + 1..i + nb.len()].iter().zip(&nb[1..]).all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return true;
        }
        i += 1;
    }
    false
}

fn open_shadow_root(dom: &Dom, host: NodeId) -> Option<NodeId> {
    let sr = dom.shadow_root(host).ok().flatten()?;
    (dom.shadow_root_mode(sr).ok().flatten() == Some(pyro_dom::ShadowRootMode::Open)).then_some(sr)
}

/// A text locator's matcher, as Playwright's `createTextMatcher`: a regex
/// (tested against the normalized text), `strict` (an exact string: the
/// whole normalized text, or for the legacy `text="…"` engine one run of
/// the element's own text nodes) or `lax` (a case-insensitive substring).
struct TextMatcher<'a> {
    want: &'a Pattern,
    strict: bool,
    legacy: bool,
    normalized_want: String,
}

impl<'a> TextMatcher<'a> {
    fn new(want: &'a Pattern, exact: bool, legacy: bool) -> Self {
        let strict = exact && !want.is_regex();
        let n = normalize(&want.text);
        TextMatcher {
            want,
            strict,
            legacy,
            normalized_want: if strict || want.is_regex() { n } else { n.to_lowercase() },
        }
    }

    fn lax(&self) -> bool {
        !self.strict && !self.want.is_regex()
    }

    fn matches(&self, t: &ElementText) -> bool {
        if let Some(re) = self.want.regex() {
            return re.find(&t.normalized).is_some();
        }
        if !self.strict {
            if self.normalized_want.is_ascii() {
                return contains_ascii_icase(&t.normalized, &self.normalized_want);
            }
            return t.normalized.to_lowercase().contains(&self.normalized_want);
        }
        if !self.legacy {
            return t.normalized == self.normalized_want;
        }
        if self.normalized_want.is_empty() && t.immediate.is_empty() {
            return true;
        }
        t.immediate.iter().any(|run| normalize(run) == self.normalized_want)
    }
}

#[derive(PartialEq, Eq)]
enum TextHit {
    None,
    OnlySelf,
    SelfAndChildren,
}

/// Playwright's `elementMatchesText`.
fn element_matches_text(dom: &Dom, cache: &mut TextCache, id: NodeId, m: &TextMatcher<'_>) -> TextHit {
    if skipped_for_text(dom, id) || !m.matches(&cache.get(dom, id)) {
        return TextHit::None;
    }
    for c in dom.children(id).into_iter().flatten() {
        if dom.element(c).is_ok() && m.matches(&cache.get(dom, c)) {
            return TextHit::SelfAndChildren;
        }
    }
    if let Some(sr) = open_shadow_root(dom, id) {
        if m.matches(&cache.get(dom, sr)) {
            return TextHit::SelfAndChildren;
        }
    }
    TextHit::OnlySelf
}

/// Pushes element children of `parent` onto `stack` in reverse document order
/// so popping visits them in document pre-order without extra allocation.
#[inline]
fn push_element_children_rev(dom: &Dom, parent: NodeId, stack: &mut Vec<NodeId>) {
    if let Ok(children) = dom.children(parent) {
        let base = stack.len();
        for c in children {
            if dom.element(c).is_ok() {
                stack.push(c);
            }
        }
        stack[base..].reverse();
    }
}

/// Returns the single non-skipped element child of `el` when `el` has no direct
/// text/cdata children, no open shadow root, is not an input button, and has
/// exactly one non-skipped element child. In that case `el`'s `ElementText` is
/// identical to that child's, so `el` can never be an `OnlySelf` match in `lax` mode.
#[inline]
fn transparent_single_child(dom: &Dom, el: NodeId) -> Option<NodeId> {
    if skipped_for_text(dom, el) || open_shadow_root(dom, el).is_some() {
        return None;
    }
    if local(dom, el) == Some("input")
        && matches!(
            dom.input_type(el),
            Ok(pyro_dom::forms::InputType::Submit
                | pyro_dom::forms::InputType::Button
                | pyro_dom::forms::InputType::Reset)
        )
    {
        return None;
    }
    let mut only: Option<NodeId> = None;
    for c in dom.children(el).into_iter().flatten() {
        match dom.node(c).map(|n| &n.kind) {
            Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                if !t.is_empty() {
                    return None;
                }
            }
            Ok(NodeKind::Element(_)) => {
                if skipped_for_text(dom, c) {
                    continue;
                }
                if only.is_some() {
                    return None;
                }
                only = Some(c);
            }
            _ => {}
        }
    }
    only
}

/// Whether `el` has any element child or an open shadow root.
#[inline]
fn has_element_child_or_shadow(dom: &Dom, el: NodeId) -> bool {
    if open_shadow_root(dom, el).is_some() {
        return true;
    }
    let Ok(mut c) = dom.first_child(el) else {
        return false;
    };
    while let Some(id) = c {
        if dom.element(id).is_ok() {
            return true;
        }
        c = dom.next_sibling(id).ok().flatten();
    }
    false
}

/// Exact top-down descent for non-legacy ASCII search on a single element `subroot`
/// already known to contain `prepared` (`exact_check` is `Some` when `exact: true`).
fn by_text_topdown_exact(
    dom: &Dom,
    subroot: NodeId,
    prepared: &PreparedPattern<'_>,
    exact_check: Option<&PreparedPattern<'_>>,
    limit: Option<usize>,
    out: &mut Vec<NodeId>,
) {
    let mut stack = Vec::with_capacity(32);
    let mut matched_children = Vec::with_capacity(16);
    stack.push(subroot);
    while let Some(el) = stack.pop() {
        matched_children.clear();
        let mut any_child = false;
        if let Ok(children) = dom.children(el) {
            for c in children {
                if dom.element(c).is_ok()
                    && !matches!(local(dom, c), Some("script" | "noscript" | "style" | "head"))
                    && prepared.matches_element_text(dom, c)
                {
                    any_child = true;
                    matched_children.push(c);
                }
            }
        }
        if !any_child {
            if let Some(sr) = open_shadow_root(dom, el) {
                if prepared.matches_element_text(dom, sr) {
                    any_child = true;
                }
            }
        }
        if !any_child {
            if exact_check.is_none_or(|ex| ex.matches_element_text(dom, el)) {
                out.push(el);
                if limit.is_some_and(|lim| out.len() >= lim) {
                    return;
                }
            }
        } else {
            for &c in matched_children.iter().rev() {
                stack.push(c);
            }
        }
    }
}

/// Playwright's text engine over `root` (a candidate itself) and the
/// elements inside it: an element matches when its text does and no child
/// element's text does (the legacy `text="…"` engine also keeps strict
/// matches whose children match too). Uses single-pass streaming DFS for ASCII
/// substring and exact search to avoid O(depth * N) repeated subtree scans.
fn by_text_limited(
    dom: &Dom,
    root: NodeId,
    want: &Pattern,
    exact: bool,
    legacy: bool,
    limit: Option<usize>,
    out: &mut Vec<NodeId>,
) {
    let prepared_exact = exact.then(|| PreparedPattern::new(want, true));
    let prepared = if exact && !legacy && !want.is_regex() {
        PreparedPattern::new_substring_case_sensitive(want)
    } else {
        PreparedPattern::new(want, false)
    };
    // Single-pass zero-allocation streaming fast path for non-legacy ASCII
    // substring & exact text search: scans the DOM tree ONCE in document order.
    if !legacy && prepared.can_stream_ascii() && !prepared.normalized.is_empty() {
        let exact_ref = prepared_exact.as_ref();
        let mut start = root;
        while let Some(only) = transparent_single_child(dom, start) {
            start = only;
        }
        if matches!(local(dom, start), Some("script" | "noscript" | "style" | "head")) || skipped_for_text(dom, start) {
            return;
        }
        // Frame on the explicit DFS stack: `(element, next_child_to_visit, descendant_matched)`.
        let mut anc: Vec<(NodeId, Option<NodeId>, bool)> = Vec::with_capacity(32);
        let mut st = StreamTextState::new(&prepared);
        // Depth in `anc` (1-based) where the current partial KMP match began (0 when `st.matched == 0`).
        let mut match_start_depth: usize = 0;

        // Check `start` itself if it is a leaf button `<input>`.
        if local(dom, start) == Some("input")
            && matches!(
                dom.input_type(start),
                Ok(pyro_dom::forms::InputType::Submit
                    | pyro_dom::forms::InputType::Button
                    | pyro_dom::forms::InputType::Reset)
            )
        {
            let v = dom.value(start).unwrap_or_default();
            if exact_ref.unwrap_or(&prepared).matches_str(&v) {
                out.push(start);
            }
            return;
        }
        let has_shadows = dom.shadow_root_count() != 0;
        if has_shadows && open_shadow_root(dom, start).is_some() {
            if prepared.matches_element_text(dom, start) {
                by_text_topdown_exact(dom, start, &prepared, exact_ref, limit, out);
            }
            return;
        }
        anc.push((start, dom.first_child(start).ok().flatten(), false));

        while let Some((el, next_child, _)) = anc.last_mut() {
            let cur_el = *el;
            let Some(child) = *next_child else {
                anc.pop();
                if match_start_depth > anc.len() {
                    match_start_depth = anc.len();
                }
                continue;
            };
            *next_child = dom.next_sibling(child).ok().flatten();

            let matched = match dom.node(child).map(|n| &n.kind) {
                Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                    let was_zero = st.matched == 0;
                    let hit = st.feed(t);
                    if !hit && was_zero && st.matched > 0 {
                        match_start_depth = anc.len();
                    } else if !hit && st.matched == 0 {
                        match_start_depth = 0;
                    }
                    hit
                }
                Ok(NodeKind::Element(e)) => {
                    let tag = &*e.name.local;
                    if matches!(tag, "script" | "noscript" | "style" | "head") {
                        continue;
                    }
                    if has_shadows && open_shadow_root(dom, child).is_some() {
                        // Fall back to exact top-down on shadow hosts.
                        if prepared.matches_element_text(dom, child) {
                            by_text_topdown_exact(dom, child, &prepared, exact_ref, limit, out);
                            for frame in anc.iter_mut() {
                                frame.2 = true;
                            }
                            if limit.is_some_and(|lim| out.len() >= lim) {
                                return;
                            }
                            st.reset();
                            match_start_depth = 0;
                        }
                        continue;
                    }
                    if tag == "input"
                        && matches!(
                            dom.input_type(child),
                            Ok(pyro_dom::forms::InputType::Submit
                                | pyro_dom::forms::InputType::Button
                                | pyro_dom::forms::InputType::Reset)
                        )
                    {
                        let v = dom.value(child).unwrap_or_default();
                        let was_zero = st.matched == 0;
                        let hit = st.feed(&v);
                        if hit {
                            if was_zero {
                                if exact_ref.is_none_or(|ex| ex.matches_str(&v)) {
                                    out.push(child);
                                    for frame in anc.iter_mut() {
                                        frame.2 = true;
                                    }
                                    if limit.is_some_and(|lim| out.len() >= lim) {
                                        return;
                                    }
                                }
                                st.reset();
                                match_start_depth = 0;
                                continue;
                            }
                            true
                        } else {
                            if was_zero && st.matched > 0 {
                                match_start_depth = anc.len();
                            } else if st.matched == 0 {
                                match_start_depth = 0;
                            }
                            false
                        }
                    } else {
                        anc.push((child, dom.first_child(child).ok().flatten(), false));
                        continue;
                    }
                }
                _ => continue,
            };

            if matched {
                let depth = anc.len();
                let target_depth = if match_start_depth == 0 || match_start_depth >= depth {
                    depth
                } else {
                    match_start_depth
                };
                if target_depth == depth {
                    // Match started and ended inside `cur_el`.
                    if !has_element_child_or_shadow(dom, cur_el) {
                        if exact_ref.is_none_or(|ex| ex.matches_element_text(dom, cur_el)) {
                            out.push(cur_el);
                        }
                    } else {
                        by_text_topdown_exact(dom, cur_el, &prepared, exact_ref, limit, out);
                    }
                    for frame in anc.iter_mut() {
                        frame.2 = true;
                    }
                    if limit.is_some_and(|lim| out.len() >= lim) {
                        return;
                    }
                    // Skip remaining children of `cur_el` and unwind it.
                    anc.pop();
                    st.reset();
                    match_start_depth = 0;
                } else {
                    // Cross-element match spanning up to `anc[target_depth - 1]`.
                    let (lca, _, already_emitted) = anc[target_depth - 1];
                    if !already_emitted {
                        by_text_topdown_exact(dom, lca, &prepared, exact_ref, limit, out);
                        for frame in anc[..target_depth].iter_mut() {
                            frame.2 = true;
                        }
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            return;
                        }
                        // Unwind out of `lca` so we don't revisit its subtree.
                        anc.truncate(target_depth - 1);
                    } else if prepared.matches_element_text(dom, cur_el) {
                        by_text_topdown_exact(dom, cur_el, &prepared, exact_ref, limit, out);
                        for frame in anc.iter_mut() {
                            frame.2 = true;
                        }
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            return;
                        }
                        anc.pop();
                    }
                    st.reset();
                    match_start_depth = 0;
                }
            }
        }
        return;
    }

    if exact && legacy && !want.is_regex() {
        let ex = prepared_exact.as_ref().expect("exact");
        let want_empty = ex.normalized.is_empty();
        let mut run = String::new();
        let mut stack = Vec::with_capacity(64);
        stack.push(root);
        while let Some(el) = stack.pop() {
            let tag = local(dom, el);
            if matches!(tag, Some("script" | "noscript" | "style" | "head")) {
                continue;
            }
            let input_button = tag == Some("input")
                && matches!(
                    dom.input_type(el),
                    Ok(pyro_dom::forms::InputType::Submit
                        | pyro_dom::forms::InputType::Button
                        | pyro_dom::forms::InputType::Reset)
                );
            if input_button {
                if !skipped_for_text(dom, el) {
                    let v = dom.value(el).unwrap_or_default();
                    if ex.matches_str(&v) {
                        out.push(el);
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            return;
                        }
                    }
                }
                continue;
            }
            let check_self = !skipped_for_text(dom, el);
            let mut matched = false;
            let mut had_run = false;
            let mut single_text: Option<&str> = None;
            run.clear();
            let mark = stack.len();
            for c in dom.children(el).into_iter().flatten() {
                match dom.node(c).map(|n| &n.kind) {
                    Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                        if check_self && !matched {
                            if !run.is_empty() {
                                run.push_str(t);
                            } else if let Some(prev) = single_text {
                                run.push_str(prev);
                                run.push_str(t);
                                single_text = None;
                            } else if !t.is_empty() {
                                single_text = Some(t);
                            }
                        }
                    }
                    Ok(NodeKind::Comment(_)) => {}
                    Ok(NodeKind::Element(_)) => {
                        stack.push(c);
                        if check_self && !matched {
                            if let Some(prev) = single_text.take() {
                                had_run = true;
                                if ex.matches_str(prev) {
                                    matched = true;
                                }
                            } else if !run.is_empty() {
                                had_run = true;
                                if ex.matches_str(&run) {
                                    matched = true;
                                }
                                run.clear();
                            }
                        }
                    }
                    Ok(_) => {
                        if check_self && !matched {
                            if let Some(prev) = single_text.take() {
                                had_run = true;
                                if ex.matches_str(prev) {
                                    matched = true;
                                }
                            } else if !run.is_empty() {
                                had_run = true;
                                if ex.matches_str(&run) {
                                    matched = true;
                                }
                                run.clear();
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
            stack[mark..].reverse();
            if check_self {
                if !matched {
                    if let Some(prev) = single_text.take() {
                        had_run = true;
                        matched = ex.matches_str(prev);
                    } else if !run.is_empty() {
                        had_run = true;
                        matched = ex.matches_str(&run);
                    }
                }
                if !matched && want_empty && !had_run {
                    matched = true;
                }
                if matched {
                    out.push(el);
                    if limit.is_some_and(|lim| out.len() >= lim) {
                        return;
                    }
                }
            }
        }
        return;
    }

    if let Some(re) = want.regex() {
        if !legacy && dom.shadow_root_count() == 0 {
            if skipped_for_text(dom, root) {
                return;
            }
            struct Frame {
                el: NodeId,
                next_child: Option<NodeId>,
                start_len: usize,
                child_matched: bool,
                last_failed_slice: Option<(usize, usize)>,
            }
            let mut raw_buf = String::with_capacity(1024);
            let mut norm_buf = String::with_capacity(256);
            let mut stack: Vec<Frame> = Vec::with_capacity(32);
            let test_slice = |raw: &str, norm_buf: &mut String| -> bool {
                if !want.regex_prefilter_raw_pass(raw) {
                    return false;
                }
                if is_normalized_ascii(raw) {
                    want.regex_prefilter_pass(raw) && re.find(raw).is_some()
                } else {
                    norm_buf.clear();
                    normalize_into(raw, norm_buf);
                    want.regex_prefilter_pass(norm_buf) && re.find(norm_buf).is_some()
                }
            };
            stack.push(Frame {
                el: root,
                next_child: dom.first_child(root).ok().flatten(),
                start_len: 0,
                child_matched: false,
                last_failed_slice: None,
            });
            while let Some(top) = stack.last_mut() {
                if let Some(child) = top.next_child {
                    top.next_child = dom.next_sibling(child).ok().flatten();
                    match dom.node(child).map(|n| &n.kind) {
                        Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                            raw_buf.push_str(t);
                        }
                        Ok(NodeKind::Element(e)) => {
                            let tag = &*e.name.local;
                            if matches!(tag, "script" | "noscript" | "style" | "head") {
                                continue;
                            }
                            if tag == "input"
                                && matches!(
                                    dom.input_type(child),
                                    Ok(pyro_dom::forms::InputType::Submit
                                        | pyro_dom::forms::InputType::Button
                                        | pyro_dom::forms::InputType::Reset)
                                )
                            {
                                let v = dom.value(child).unwrap_or_default();
                                if test_slice(&v, &mut norm_buf) {
                                    out.push(child);
                                    top.child_matched = true;
                                    if limit.is_some_and(|lim| out.len() >= lim) {
                                        return;
                                    }
                                }
                                raw_buf.push_str(&v);
                            } else {
                                let start_len = raw_buf.len();
                                stack.push(Frame {
                                    el: child,
                                    next_child: dom.first_child(child).ok().flatten(),
                                    start_len,
                                    child_matched: false,
                                    last_failed_slice: None,
                                });
                            }
                        }
                        _ => {}
                    }
                } else {
                    let frame = stack.pop().unwrap();
                    let end_len = raw_buf.len();
                    let cur_range = (frame.start_len, end_len);
                    let matched = !frame.child_matched
                        && frame.last_failed_slice != Some(cur_range)
                        && test_slice(&raw_buf[frame.start_len..end_len], &mut norm_buf);
                    if matched {
                        out.push(frame.el);
                        if let Some(parent) = stack.last_mut() {
                            parent.child_matched = true;
                        }
                        if limit.is_some_and(|lim| out.len() >= lim) {
                            return;
                        }
                    } else if frame.child_matched {
                        if let Some(parent) = stack.last_mut() {
                            parent.child_matched = true;
                        }
                    } else if let Some(parent) = stack.last_mut() {
                        parent.last_failed_slice = Some(cur_range);
                    }
                }
            }
            return;
        }
    }

    let m = TextMatcher::new(want, exact, legacy);
    let mut cache = TextCache::new(m.strict && legacy);
    let lax = m.lax();
    let mut stack = Vec::with_capacity(64);
    stack.push(root);
    while let Some(el) = stack.pop() {
        if matches!(local(dom, el), Some("script" | "noscript" | "style" | "head")) {
            continue;
        }
        let hit = element_matches_text(dom, &mut cache, el, &m);
        match hit {
            TextHit::None => {
                if lax {
                    continue;
                }
                if m.strict && !m.normalized_want.is_empty() && !cache.get(dom, el).normalized.contains(&m.normalized_want) {
                    continue;
                }
            }
            TextHit::OnlySelf => {
                out.push(el);
                if limit.is_some_and(|lim| out.len() >= lim) {
                    return;
                }
                if lax {
                    continue;
                }
            }
            TextHit::SelfAndChildren => {
                if m.strict && legacy {
                    out.push(el);
                    if limit.is_some_and(|lim| out.len() >= lim) {
                        return;
                    }
                }
            }
        }
        push_element_children_rev(dom, el, &mut stack);
    }
}

/// Memoized check for whether `el` or any DOM element ancestor has
/// `aria-disabled="true"` (used by `getByRole(..., { disabled })`).
fn aria_disabled_true_memo(
    dom: &Dom,
    el: NodeId,
    cache: &mut FxHashMap<NodeId, bool>,
    chain: &mut Vec<NodeId>,
) -> bool {
    if let Some(&v) = cache.get(&el) {
        return v;
    }
    chain.clear();
    let mut is_disabled = false;
    for a in self_and_ancestors(dom, el) {
        if let Some(&cached) = cache.get(&a) {
            is_disabled = cached;
            break;
        }
        chain.push(a);
        if attr(dom, a, "aria-disabled") == Some("true") {
            is_disabled = true;
            break;
        }
    }
    for &a in chain.iter() {
        cache.insert(a, is_disabled);
    }
    is_disabled
}

/// Memoized check for whether `el` or any ARIA ancestor is hidden from the
/// accessibility tree (`style`/`script`/`noscript`/`template`, `display:none`,
/// `aria-hidden="true"`, or non-slotted light DOM).
fn aria_tree_hidden_memo(
    dom: &Dom,
    style: &pyro_dom::style::StyleEngine,
    el: NodeId,
    has_shadows: bool,
    cache: &mut FxHashMap<NodeId, bool>,
    chain: &mut Vec<NodeId>,
) -> bool {
    if let Some(&h) = cache.get(&el) {
        return h;
    }
    chain.clear();
    let mut hidden = false;
    for a in aria_ancestors(dom, el) {
        if let Some(&cached) = cache.get(&a) {
            hidden = cached;
            break;
        }
        let self_hidden = matches!(local(dom, a), Some("style" | "script" | "noscript" | "template"))
            || style.has_display_none(dom, a)
            || aria_true(dom, a, "aria-hidden")
            || (has_shadows && non_slotted(dom, a));
        chain.push(a);
        if self_hidden {
            hidden = true;
            break;
        }
    }
    for &a in chain.iter() {
        cache.insert(a, hidden);
    }
    hidden
}

/// Zero-allocation leaf and shallow-subtree text check for simple name-from-content
/// elements (e.g. `<button>btn 1999</button>`, `<button><svg aria-hidden="true">...</svg><span>Save</span></button>`).
/// Returns `Some(matched)` when the element's accessible name is provably its
/// text content, or `None` to fall back to full `Names::name_for`.
#[inline]
fn try_match_leaf_accessible_name(
    dom: &Dom,
    doc: NodeId,
    style: &pyro_dom::style::StyleEngine,
    pseudo_content: &PseudoContent,
    has_shadows: bool,
    has_labels: &std::cell::OnceCell<bool>,
    el: NodeId,
    role_s: &str,
    want: &PreparedPattern<'_>,
) -> Option<bool> {
    if !allows_name_from_content(role_s, false) {
        return None;
    }
    let e = dom.element(el).ok()?;
    if !e.is_html() {
        return None;
    }
    let tag = &*e.name.local;
    if matches!(tag, "input" | "textarea" | "select" | "output" | "fieldset" | "table" | "figure" | "img" | "area" | "svg") {
        return None;
    }
    if tag == "button" {
        let any_label = *has_labels.get_or_init(|| {
            let mut found = false;
            let _ = dom.walk_filtered(doc, pyro_dom::select_query::subtree_bits::HAS_LABEL, |n, _| {
                if local(dom, n) == Some("label") {
                    found = true;
                    return pyro_dom::select_query::WalkControl::Stop;
                }
                pyro_dom::select_query::WalkControl::Continue
            });
            found
        });
        if any_label
            && (e.attr("id").is_some()
                || self_and_ancestors(dom, el).skip(1).any(|a| local(dom, a) == Some("label")))
        {
            return None;
        }
    }
    let has_aria_attrs = (!e.attrs.is_empty()
        && (e.attr("aria-labelledby").is_some()
            || e.attr("aria-label").is_some()
            || e.attr("aria-owns").is_some()))
        || (dom.has_internals()
            && (dom.default_aria(el, "aria-labelledby").is_some()
                || dom.default_aria(el, "aria-label").is_some()))
        || (dom.has_aria_explicit_refs()
            && dom.aria_explicit_refs(el, "internals:aria-labelledby").is_some());
    if has_aria_attrs || (has_shadows && dom.shadow_root(el).ok().flatten().is_some()) {
        return None;
    }
    let any_pseudo = *pseudo_content.get_or_init(|| style.may_have_generated_before_after(dom));
    if any_pseudo && style.element_has_generated_before_after(dom, el) {
        return None;
    }
    let mut children = dom.children(el).into_iter().flatten();
    if let (Some(c), None) = (children.next(), children.next()) {
        if let Ok(NodeKind::Text(t)) = dom.node(c).map(|n| &n.kind) {
            if !t.trim().is_empty() {
                return Some(want.matches_str(t));
            }
            return None;
        }
    }
    if !want.can_stream_ascii() {
        return None;
    }
    #[derive(Clone, Copy)]
    enum Step {
        Node(NodeId),
        Space,
    }
    let mut stack = [Step::Space; 32];
    let mut top = 0usize;
    let push_children = |parent: NodeId, stack: &mut [Step; 32], top: &mut usize| -> bool {
        let base = *top;
        for c in dom.children(parent).into_iter().flatten() {
            if *top >= stack.len() {
                return false;
            }
            stack[*top] = Step::Node(c);
            *top += 1;
        }
        stack[base..*top].reverse();
        true
    };
    if !push_children(el, &mut stack, &mut top) {
        return None;
    }
    let mut st = StreamTextState::new(want);
    let mut visited = 0usize;
    while top > 0 {
        top -= 1;
        match stack[top] {
            Step::Space => {
                if st.feed(" ") {
                    return Some(true);
                }
                if st.failed {
                    return Some(false);
                }
            }
            Step::Node(c) => match dom.node(c).map(|n| &n.kind) {
                Ok(NodeKind::Text(t)) => {
                    visited += 1;
                    if visited > 16 {
                        return None;
                    }
                    if st.feed(t) {
                        return Some(true);
                    }
                    if st.failed {
                        return Some(false);
                    }
                }
                Ok(NodeKind::Element(ce)) => {
                    if aria_true(dom, c, "aria-hidden") {
                        continue;
                    }
                    if !ce.is_html() {
                        return None;
                    }
                    let ctag = &*ce.name.local;
                    if matches!(ctag, "style" | "script" | "noscript" | "template") {
                        continue;
                    }
                    visited += 1;
                    if visited > 16 {
                        return None;
                    }
                    if matches!(
                        ctag,
                        "input" | "textarea" | "select" | "output" | "fieldset" | "table"
                            | "figure" | "img" | "area" | "svg" | "br" | "optgroup" | "option" | "slot"
                    ) {
                        return None;
                    }
                    if has_aria_labelledby(dom, c)
                        || aria_attr(dom, c, "aria-label").is_some()
                        || ce.attr("title").is_some()
                        || ce.attr("aria-owns").is_some()
                        || (has_shadows && (dom.shadow_root(c).ok().flatten().is_some() || non_slotted(dom, c)))
                        || (any_pseudo && style.element_has_generated_before_after(dom, c))
                        || style.has_display_none(dom, c)
                        || style.has_visibility_hidden_inherited(dom, c)
                    {
                        return None;
                    }
                    if !style.is_inline_display(dom, c) {
                        if st.feed(" ") {
                            return Some(true);
                        }
                        if st.failed {
                            return Some(false);
                        }
                        if top >= stack.len() {
                            return None;
                        }
                        stack[top] = Step::Space;
                        top += 1;
                    }
                    if !push_children(c, &mut stack, &mut top) {
                        return None;
                    }
                }
                _ => {}
            },
        }
    }
    if !st.started {
        return None;
    }
    Some(st.finish())
}

#[inline]
fn ascii_lower_cow(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(s.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Sorts `nodes` into DFS document order using `EulerWalk` in O(k log k) when
/// all nodes belong to `base`'s tree scope, falling back to `compare_document_position`
/// for cross-shadow-root results.
fn sort_nodes_document_order(dom: &Dom, doc: NodeId, base: NodeId, nodes: &mut [NodeId]) {
    if nodes.len() <= 1 {
        return;
    }
    let scope_root = dom.root_node(base, false).unwrap_or(doc);
    if let Ok(walk) = dom.euler_walk(scope_root) {
        if nodes.iter().all(|&n| walk.walk_order(n).is_some()) {
            nodes.sort_unstable_by_key(|&n| walk.walk_order(n).unwrap_or(u32::MAX));
            return;
        }
    }
    nodes.sort_unstable_by(|&a, &b| {
        if a == b {
            std::cmp::Ordering::Equal
        } else {
            let pos = dom.compare_document_position(a, b).unwrap_or(0);
            if pos & 4 != 0 {
                std::cmp::Ordering::Less
            } else if pos & 2 != 0 {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        }
    });
}

/// Drops nulls and `false` from a serialized locator, for messages.
fn prune(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(_, v)| !v.is_null() && *v != Value::Bool(false))
                .map(|(k, v)| (k, prune(v)))
                .collect(),
        ),
        v => v,
    }
}

impl Locator {
    fn describe(&self) -> String {
        serde_json::to_value(self).map(prune).map(|v| v.to_string()).unwrap_or_default()
    }

    fn validate(&self) -> CdpResult<()> {
        let kinds = [
            self.css.is_some(),
            self.xpath.is_some(),
            self.of.is_some(),
            self.test_id.is_some(),
            self.text.is_some(),
            self.role.is_some(),
            self.label.is_some(),
            self.placeholder.is_some(),
            self.aria_ref.is_some(),
            self.object_id.is_some(),
            self.backend_node_id.is_some(),
        ];
        if kinds.iter().filter(|k| **k).count() != 1 {
            return Err(CdpError::invalid_params(
                "locator needs exactly one of css, xpath, testId, text, role, label, placeholder, ariaRef, objectId, backendNodeId, of",
            ));
        }
        if self.has_role_states() && self.role.is_none() {
            return Err(CdpError::invalid_params(
                "checked, pressed, disabled, expanded, selected and level need a role",
            ));
        }
        for l in self.within.iter().chain(self.of.iter()).map(|b| &**b).chain(self.or.iter()).chain(self.and.iter()) {
            l.validate()?;
        }
        if let Some(f) = &self.filter {
            for l in [&f.has, &f.has_not].into_iter().flatten() {
                l.validate()?;
            }
        }
        Ok(())
    }

    /// Plain CSS selector with no chaining, combinators, filters, or `nth`.
    #[inline]
    fn plain_css(&self) -> Option<&str> {
        if self.within.is_none()
            && self.of.is_none()
            && self.or.is_empty()
            && self.and.is_empty()
            && self.filter.is_none()
            && self.nth.is_none()
        {
            self.css.as_deref()
        } else {
            None
        }
    }

    /// Whether this locator's inner anchor is selective enough to evaluate
    /// bottom-up against `base` and verify `within` ancestry via `EulerWalk`
    /// (or ancestor `dom.matches`) instead of scanning every `within` root.
    fn prefer_bottom_up_within(&self, dom: &Dom, base: NodeId) -> bool {
        if self.of.is_some() {
            return false;
        }
        if self.test_id.as_ref().is_some_and(|p| !p.is_regex()) {
            return true;
        }
        if self
            .css
            .as_deref()
            .is_some_and(|c| c.starts_with('#') && !c.contains([' ', '>', '+', '~', ',']))
        {
            return true;
        }
        if let Some(role) = &self.role {
            let role = ascii_lower_cow(role);
            if let Some(role_id) = RoleId::parse(&role) {
                if self.name.is_some() {
                    return true;
                }
                if dom.semantic_role_count(base, role_id).is_ok_and(|c| c <= 16) {
                    return true;
                }
            }
        }
        false
    }

    fn resolve(&self, page: &PageDom, selectors: &RefCell<SelectorCache>) -> CdpResult<Vec<NodeId>> {
        self.resolve_cached(page, selectors, page.document(), None)
    }

    /// Strict-mode resolution with `limit = Some(2)` pushdown: short-circuits
    /// once 2 matches are seen, and only re-resolves without limit on the rare
    /// strict-mode violation error path to preserve exact match counts.
    fn resolve_single(&self, page: &PageDom, selectors: &RefCell<SelectorCache>) -> CdpResult<Option<NodeId>> {
        let found = self.resolve_cached(page, selectors, page.document(), Some(2))?;
        if found.len() <= 1 {
            return Ok(found.into_iter().next());
        }
        let all = self.resolve_cached(page, selectors, page.document(), None)?;
        single(&all, &page.dom.borrow(), self)
    }

    fn is_cacheable(&self) -> bool {
        if self.aria_ref.is_some()
            || self.object_id.is_some()
            || self.backend_node_id.is_some()
            || self.resolved_node.is_some()
        {
            return false;
        }
        if let Some(of) = &self.of {
            if !of.is_cacheable() {
                return false;
            }
        }
        if let Some(w) = &self.within {
            if !w.is_cacheable() {
                return false;
            }
        }
        if let Some(f) = &self.filter {
            if f.has.as_deref().is_some_and(|h| !h.is_cacheable())
                || f.has_not.as_deref().is_some_and(|h| !h.is_cacheable())
            {
                return false;
            }
        }
        self.or.iter().all(Locator::is_cacheable) && self.and.iter().all(Locator::is_cacheable)
    }

    fn hash_key<H: std::hash::Hasher>(&self, state: &mut H) {
        use std::hash::Hash;
        self.css.hash(state);
        self.xpath.hash(state);
        self.of.as_deref().is_some().hash(state);
        if let Some(of) = &self.of {
            of.hash_key(state);
        }
        self.test_id.hash(state);
        self.test_id_attribute.hash(state);
        self.text.hash(state);
        self.role.hash(state);
        self.name.hash(state);
        hash_opt_value(&self.checked, state);
        hash_opt_value(&self.pressed, state);
        self.disabled.hash(state);
        self.expanded.hash(state);
        self.selected.hash(state);
        self.level.hash(state);
        self.include_hidden.hash(state);
        self.label.hash(state);
        self.placeholder.hash(state);
        self.exact.hash(state);
        self.legacy_text.hash(state);
        self.within.as_deref().is_some().hash(state);
        if let Some(w) = &self.within {
            w.hash_key(state);
        }
        self.filter.is_some().hash(state);
        if let Some(f) = &self.filter {
            f.visible.hash(state);
            f.has_text.hash(state);
            f.has_not_text.hash(state);
            f.has.as_deref().is_some().hash(state);
            if let Some(h) = &f.has {
                h.hash_key(state);
            }
            f.has_not.as_deref().is_some().hash(state);
            if let Some(h) = &f.has_not {
                h.hash_key(state);
            }
        }
        self.nth.hash(state);
        self.or.len().hash(state);
        for o in &self.or {
            o.hash_key(state);
        }
        self.and.len().hash(state);
        for a in &self.and {
            a.hash_key(state);
        }
    }

    fn eq_key(&self, other: &Self) -> bool {
        self.css == other.css
            && self.xpath == other.xpath
            && self.test_id == other.test_id
            && self.test_id_attribute == other.test_id_attribute
            && self.text == other.text
            && self.role == other.role
            && self.name == other.name
            && self.checked == other.checked
            && self.pressed == other.pressed
            && self.disabled == other.disabled
            && self.expanded == other.expanded
            && self.selected == other.selected
            && self.level == other.level
            && self.include_hidden == other.include_hidden
            && self.label == other.label
            && self.placeholder == other.placeholder
            && self.exact == other.exact
            && self.legacy_text == other.legacy_text
            && self.nth == other.nth
            && match (&self.of, &other.of) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_key(b),
                _ => false,
            }
            && match (&self.within, &other.within) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_key(b),
                _ => false,
            }
            && match (&self.filter, &other.filter) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.visible == b.visible
                        && a.has_text == b.has_text
                        && a.has_not_text == b.has_not_text
                        && match (&a.has, &b.has) {
                            (None, None) => true,
                            (Some(x), Some(y)) => x.eq_key(y),
                            _ => false,
                        }
                        && match (&a.has_not, &b.has_not) {
                            (None, None) => true,
                            (Some(x), Some(y)) => x.eq_key(y),
                            _ => false,
                        }
                }
                _ => false,
            }
            && self.or.len() == other.or.len()
            && self.or.iter().zip(&other.or).all(|(a, b)| a.eq_key(b))
            && self.and.len() == other.and.len()
            && self.and.iter().zip(&other.and).all(|(a, b)| a.eq_key(b))
    }

    fn resolve_cached(
        &self,
        page: &PageDom,
        selectors: &RefCell<SelectorCache>,
        base: NodeId,
        limit: Option<usize>,
    ) -> CdpResult<Vec<NodeId>> {
        if !self.is_cacheable() {
            return self.resolve_at_limited(page, selectors, base, limit);
        }
        let stamp = locator_cache_stamp(page);
        let key_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = FxHasher::default();
            base.hash(&mut h);
            limit.hash(&mut h);
            self.hash_key(&mut h);
            h.finish()
        };
        if let Some(hit) = LOCATOR_RESULT_CACHE.with(|c| {
            let cache = c.borrow();
            if cache.stamp != stamp {
                return None;
            }
            cache
                .entries
                .iter()
                .find(|e| e.hash == key_hash && e.base == base && e.limit == limit && e.locator.eq_key(self))
                .map(|e| e.result.clone())
        }) {
            return Ok(hit);
        }
        let result = self.resolve_at_limited(page, selectors, base, limit)?;
        // Re-check stamp after resolution in case layout/style flushed and bumped generation.
        let post_stamp = locator_cache_stamp(page);
        LOCATOR_RESULT_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if cache.stamp != post_stamp {
                cache.stamp = post_stamp;
                cache.entries.clear();
            }
            if cache.entries.len() >= LOCATOR_CACHE_CAP {
                cache.entries.remove(0);
            }
            cache.entries.push(LocatorCacheEntry {
                hash: key_hash,
                base,
                limit,
                locator: self.clone(),
                result: result.clone(),
            });
        });
        Ok(result)
    }

    /// Matches inside `base` (the document, or the element a `has` filter tests),
    /// stopping early once `limit` matches are collected when semantics allow.
    fn resolve_at_limited(
        &self,
        page: &PageDom,
        selectors: &RefCell<SelectorCache>,
        base: NodeId,
        limit: Option<usize>,
    ) -> CdpResult<Vec<NodeId>> {
        let effective_limit = match self.nth {
            Some(n) if n >= 0 => Some((n as usize).saturating_add(1)),
            Some(_) => None,
            None => limit,
        };
        let can_push_limit = self.or.is_empty() && self.and.is_empty() && self.filter.is_none();
        let inner_limit = if can_push_limit { effective_limit } else { None };

        let mut found = Vec::new();
        let mut handled_within = false;
        if let Some(outer) = &self.within {
            let invert = {
                let dom = page.dom.borrow();
                self.prefer_bottom_up_within(&dom, base)
            };
            if invert {
                handled_within = true;
                let cands = self.matches_in_limited(page, selectors, base, None)?;
                if !cands.is_empty() {
                    if let Some(outer_css) = outer.plain_css() {
                        let sel = selectors
                            .borrow_mut()
                            .get(outer_css)
                            .map_err(|_| CdpError::invalid_params("invalid css selector"))?;
                        let dom = page.dom.borrow();
                        for cand in cands {
                            let mut cur = dom.parent_element(cand).ok().flatten();
                            let mut ok = false;
                            while let Some(anc) = cur {
                                if anc == base {
                                    break;
                                }
                                if dom.element_matches(anc, &sel).unwrap_or(false) {
                                    ok = true;
                                    break;
                                }
                                cur = dom.parent_element(anc).ok().flatten();
                            }
                            if ok {
                                found.push(cand);
                                if inner_limit.is_some_and(|lim| found.len() >= lim) {
                                    break;
                                }
                            }
                        }
                    } else {
                        let roots = outer.resolve_at_limited(page, selectors, base, None)?;
                        if !roots.is_empty() {
                            let dom = page.dom.borrow();
                            let scope_root = dom.root_node(base, false).unwrap_or_else(|_| page.document());
                            let walk = dom.euler_walk(scope_root).ok();
                            let merged_roots = walk.as_ref().map(|w| {
                                let mut ivals: Vec<(u32, u32)> = roots
                                    .iter()
                                    .filter_map(|&r| w.entry(r).map(|e| (e.enter, e.exit)))
                                    .collect();
                                ivals.sort_unstable_by_key(|&(enter, exit)| (enter, std::cmp::Reverse(exit)));
                                let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ivals.len());
                                for (enter, exit) in ivals {
                                    if merged.last().is_none_or(|&(_, prev_exit)| exit > prev_exit) {
                                        merged.push((enter, exit));
                                    }
                                }
                                merged
                            });
                            for cand in cands {
                                let ok = match (&walk, &merged_roots) {
                                    (Some(w), Some(merged)) => w.entry(cand).is_some_and(|ce| {
                                        let idx = merged.partition_point(|&(enter, _)| enter < ce.enter);
                                        idx > 0 && ce.exit <= merged[idx - 1].1
                                    }),
                                    _ => roots.iter().any(|&r| r != cand && contains(&dom, r, cand)),
                                };
                                if ok {
                                    found.push(cand);
                                    if inner_limit.is_some_and(|lim| found.len() >= lim) {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !handled_within {
            let roots = match &self.within {
                Some(outer) => outer.resolve_at_limited(page, selectors, base, None)?,
                None => vec![base],
            };
            if let Some(of) = &self.of {
                let mut seen = FxHashSet::default();
                for root in roots {
                    let rem = inner_limit.map(|lim| lim.saturating_sub(found.len()));
                    if rem == Some(0) {
                        break;
                    }
                    found.extend(
                        of.resolve_at_limited(page, selectors, root, rem)?
                            .into_iter()
                            .filter(|n| seen.insert(*n)),
                    );
                    if inner_limit.is_some_and(|lim| found.len() >= lim) {
                        found.truncate(inner_limit.unwrap());
                        break;
                    }
                }
            } else if let [root] = roots[..] {
                found = self.matches_in_limited(page, selectors, root, inner_limit)?;
            } else if let Some(css) = &self.css {
                let sel =
                    selectors.borrow_mut().get(css).map_err(|_| CdpError::invalid_params("invalid css selector"))?;
                let dom = page.dom.borrow();
                let mut seen = FxHashSet::default();
                for root in roots {
                    let rem = inner_limit.map(|lim| lim.saturating_sub(found.len()));
                    if rem == Some(0) {
                        break;
                    }
                    let batch = match rem {
                        Some(lim) => {
                            dom.query_limited(root, &sel, lim).map_err(|e| CdpError::server(format!("{e:?}")))?
                        }
                        None => dom.query_all(root, &sel).map_err(|e| CdpError::server(format!("{e:?}")))?,
                    };
                    found.extend(batch.into_iter().filter(|n| seen.insert(*n)));
                    if inner_limit.is_some_and(|lim| found.len() >= lim) {
                        found.truncate(inner_limit.unwrap());
                        break;
                    }
                }
            } else {
                let mut seen = FxHashSet::default();
                for root in roots {
                    let rem = inner_limit.map(|lim| lim.saturating_sub(found.len()));
                    if rem == Some(0) {
                        break;
                    }
                    found.extend(
                        self.matches_in_limited(page, selectors, root, rem)?
                            .into_iter()
                            .filter(|n| seen.insert(*n)),
                    );
                    if inner_limit.is_some_and(|lim| found.len() >= lim) {
                        found.truncate(inner_limit.unwrap());
                        break;
                    }
                }
            }
        }
        if !self.or.is_empty() {
            if self.or.len() == 1 {
                let other_found = self.or[0].resolve_at_limited(page, selectors, base, None)?;
                if found.is_empty() {
                    found = other_found;
                } else if !other_found.is_empty() {
                    let mut all: FxHashSet<NodeId> = found.into_iter().collect();
                    all.extend(other_found);
                    let dom = page.dom.borrow();
                    found = all.into_iter().collect();
                    sort_nodes_document_order(&dom, page.document(), base, &mut found);
                }
            } else {
                let mut all: FxHashSet<NodeId> = found.iter().copied().collect();
                for other in &self.or {
                    all.extend(other.resolve_at_limited(page, selectors, base, None)?);
                }
                let dom = page.dom.borrow();
                found = all.into_iter().collect();
                sort_nodes_document_order(&dom, page.document(), base, &mut found);
            }
        }
        for other in &self.and {
            if found.is_empty() {
                break;
            }
            if let Some(css) = other.plain_css() {
                let sel = selectors
                    .borrow_mut()
                    .get(css)
                    .map_err(|_| CdpError::invalid_params("invalid css selector"))?;
                let dom = page.dom.borrow();
                found.retain(|&n| dom.element_matches(n, &sel).unwrap_or(false));
            } else {
                let keep: FxHashSet<NodeId> =
                    other.resolve_at_limited(page, selectors, base, None)?.into_iter().collect();
                found.retain(|n| keep.contains(n));
            }
        }
        if let Some(f) = &self.filter {
            let can_invert_desc = |h: &Locator| {
                h.within.is_none()
                    && h.or.is_empty()
                    && h.and.is_empty()
                    && h.nth.is_none()
                    && (h.test_id.is_some()
                        || h.role.is_some()
                        || h.plain_css().is_some_and(|c| !c.contains(":scope")))
            };
            // Invert `filter({ has })` when `has` has a selective semantic or plain-CSS
            // anchor and no `has_text` pre-filter will already prune `found`: resolve
            // `has` once at `base`, then test ancestry in O(log k) via `EulerWalk`.
            let inverted_has = if f.has_text.is_none() && f.has_not_text.is_none() && found.len() >= 16 {
                f.has.as_deref().filter(|h| can_invert_desc(h))
            } else {
                None
            };
            if let Some(has_loc) = inverted_has {
                let has_matches = has_loc.resolve_at_limited(page, selectors, base, None)?;
                if has_matches.is_empty() {
                    found.clear();
                } else {
                    let has_euler = {
                        let dom = page.dom.borrow();
                        let ok = if let Ok(euler) = dom.euler_walk(base) {
                            let mut desc_enters: Vec<(u32, u32)> = has_matches
                                .iter()
                                .filter_map(|&m| euler.entry(m).map(|e| (e.enter, e.exit)))
                                .collect();
                            desc_enters.sort_unstable_by_key(|&(enter, _)| enter);
                            found.retain(|&n| {
                                euler.entry(n).is_some_and(|e| {
                                    let idx = desc_enters.partition_point(|&(enter, _)| enter <= e.enter);
                                    desc_enters.get(idx).is_some_and(|&(_, exit)| exit <= e.exit)
                                })
                            });
                            true
                        } else {
                            false
                        };
                        ok
                    };
                    let prepared = PreparedFilter::new(f);
                    let mut kept = Vec::with_capacity(found.len().min(effective_limit.unwrap_or(found.len())));
                    if has_euler {
                        for n in found {
                            if prepared.keeps_without_has(page, selectors, n)? {
                                kept.push(n);
                                if effective_limit.is_some_and(|lim| kept.len() >= lim) {
                                    break;
                                }
                            }
                        }
                    } else {
                        for n in found {
                            if prepared.keeps(page, selectors, n)? {
                                kept.push(n);
                                if effective_limit.is_some_and(|lim| kept.len() >= lim) {
                                    break;
                                }
                            }
                        }
                    }
                    found = kept;
                }
            } else {
                let prepared = PreparedFilter::new(f);
                if f.visible.is_none() && (prepared.has_text.is_some() || prepared.has_not_text.is_some()) {
                    let dom = page.dom.borrow();
                    if f.has.is_none() && f.has_not.is_none() {
                        let mut kept = Vec::with_capacity(found.len().min(effective_limit.unwrap_or(found.len())));
                        for n in found {
                            if prepared.has_text.as_ref().is_none_or(|p| p.matches_text_content(&dom, n))
                                && prepared.has_not_text.as_ref().is_none_or(|p| !p.matches_text_content(&dom, n))
                            {
                                kept.push(n);
                                if effective_limit.is_some_and(|lim| kept.len() >= lim) {
                                    break;
                                }
                            }
                        }
                        found = kept;
                    } else {
                        found.retain(|&n| {
                            prepared.has_text.as_ref().is_none_or(|p| p.matches_text_content(&dom, n))
                                && prepared.has_not_text.as_ref().is_none_or(|p| !p.matches_text_content(&dom, n))
                        });
                        drop(dom);
                        let mut has_not_done = false;
                        if found.len() >= 16 {
                            if let Some(hn) = f.has_not.as_deref().filter(|h| can_invert_desc(h)) {
                                let hn_matches = hn.resolve_at_limited(page, selectors, base, None)?;
                                if hn_matches.is_empty() {
                                    has_not_done = true;
                                } else {
                                    let dom = page.dom.borrow();
                                    if let Ok(euler) = dom.euler_walk(base) {
                                        let mut desc_enters: Vec<(u32, u32)> = hn_matches
                                            .iter()
                                            .filter_map(|&m| euler.entry(m).map(|e| (e.enter, e.exit)))
                                            .collect();
                                        desc_enters.sort_unstable_by_key(|&(enter, _)| enter);
                                        found.retain(|&n| {
                                            euler.entry(n).is_none_or(|e| {
                                                let idx = desc_enters.partition_point(|&(enter, _)| enter <= e.enter);
                                                !desc_enters.get(idx).is_some_and(|&(_, exit)| exit <= e.exit)
                                            })
                                        });
                                        has_not_done = true;
                                    };
                                }
                            }
                        }
                        if has_not_done && f.has.is_none() {
                            if let Some(lim) = effective_limit {
                                found.truncate(lim);
                            }
                        } else {
                            let mut kept = Vec::with_capacity(found.len().min(effective_limit.unwrap_or(found.len())));
                            for n in found {
                                let ok_not = has_not_done
                                    || match &f.has_not {
                                        Some(hn) => !hn.exists_at(page, selectors, n)?,
                                        None => true,
                                    };
                                if ok_not
                                    && match &f.has {
                                        Some(h) => h.exists_at(page, selectors, n)?,
                                        None => true,
                                    }
                                {
                                    kept.push(n);
                                    if effective_limit.is_some_and(|lim| kept.len() >= lim) {
                                        break;
                                    }
                                }
                            }
                            found = kept;
                        }
                    }
                } else {
                    let mut kept = Vec::with_capacity(found.len().min(effective_limit.unwrap_or(found.len())));
                    for n in found {
                        if prepared.keeps(page, selectors, n)? {
                            kept.push(n);
                            if effective_limit.is_some_and(|lim| kept.len() >= lim) {
                                break;
                            }
                        }
                    }
                    found = kept;
                }
            }
        }
        if let Some(nth) = self.nth {
            let len = found.len() as i64;
            let i = if nth < 0 { len + nth } else { nth };
            return Ok(if (0..len).contains(&i) { vec![found[i as usize]] } else { Vec::new() });
        }
        if let Some(lim) = effective_limit {
            if found.len() > lim {
                found.truncate(lim);
            }
        }
        Ok(found)
    }

    /// Matches strictly inside `root` (the document, or a `within` match),
    /// stopping early once `limit` matches are collected.
    fn matches_in_limited(
        &self,
        page: &PageDom,
        selectors: &RefCell<SelectorCache>,
        root: NodeId,
        limit: Option<usize>,
    ) -> CdpResult<Vec<NodeId>> {
        if limit == Some(0) {
            return Ok(Vec::new());
        }
        let dom = page.dom.borrow();
        let doc = page.document();
        let mut found = Vec::new();
        if let Some(css) = &self.css {
            let sel = selectors.borrow_mut().get(css).map_err(|_| CdpError::invalid_params("invalid css selector"))?;
            if let Some(lim) = limit {
                found = dom.query_limited(root, &sel, lim).map_err(|e| CdpError::server(format!("{e:?}")))?;
            } else {
                found = dom.query_all(root, &sel).map_err(|e| CdpError::server(format!("{e:?}")))?;
            }
        } else if let Some(xpath) = &self.xpath {
            thread_local! {
                static XPATH_CACHE: RefCell<pyro_dom::xpath::XPathCache> = RefCell::new(Default::default());
            }
            let expr = XPATH_CACHE
                .with(|c| c.borrow_mut().get(xpath))
                .map_err(|e| CdpError::invalid_params(format!("invalid xpath: {e:?}")))?;
            let value = expr
                .evaluate_limited(&dom, pyro_dom::xpath::XPathNode::Node(root), limit)
                .map_err(|e| CdpError::invalid_params(format!("invalid xpath: {e:?}")))?;
            let pyro_dom::xpath::XPathValue::NodeSet(nodes) = value else {
                return Err(CdpError::invalid_params("xpath must select nodes"));
            };
            for n in nodes {
                if let pyro_dom::xpath::XPathNode::Node(id) = n {
                    if dom.element(id).is_ok() {
                        found.push(id);
                        if limit.is_some_and(|lim| found.len() >= lim) {
                            break;
                        }
                    }
                }
            }
        } else if let Some(id) = &self.test_id {
            let name = self.test_id_attribute.as_deref().unwrap_or("data-testid");
            if !id.is_regex() {
                found = dom.nodes_with_testid_attr(root, name, &id.text).unwrap_or_default();
                if let Some(lim) = limit {
                    if found.len() > lim {
                        found.truncate(lim);
                    }
                }
            } else {
                for n in dom.all_testid_nodes(root, name).unwrap_or_default() {
                    if attr(&dom, n, name).is_some_and(|v| id.matches_exact_raw(v)) {
                        found.push(n);
                        if limit.is_some_and(|lim| found.len() >= lim) {
                            break;
                        }
                    }
                }
            }
        } else if let Some(text) = &self.text {
            // As Playwright's text engine, the scope element itself is a
            // candidate: `css('td').text('Domestic', exact)` matches the cell.
            if root == doc {
                if let Ok(Some(html)) = dom.document_element(doc) {
                    by_text_limited(&dom, html, text, self.exact, self.legacy_text, limit, &mut found);
                }
            } else if dom.element(root).is_ok() {
                by_text_limited(&dom, root, text, self.exact, self.legacy_text, limit, &mut found);
            }
        } else if let Some(role) = &self.role {
            let role = ascii_lower_cow(role);
            let Some(role_id) = RoleId::parse(&role) else {
                return Ok(found);
            };
            let candidates = dom.nodes_with_role(root, role_id).unwrap_or_default();
            if candidates.is_empty() {
                return Ok(found);
            }
            let has_states = self.has_role_states();
            let mut disabled_memo: FxHashMap<NodeId, bool> = FxHashMap::default();
            let mut hidden_chain: Vec<NodeId> = Vec::with_capacity(8);
            let mut selected_cache = pyro_dom::OptionSelectedCache::default();
            if self.include_hidden && self.name.is_none() {
                for el in candidates {
                    if role_of_str(&dom, el) == Some(&*role)
                        && (!has_states
                            || self.role_states_hold(
                                &dom,
                                el,
                                &mut disabled_memo,
                                &mut hidden_chain,
                                &mut selected_cache,
                            ))
                    {
                        found.push(el);
                        if limit.is_some_and(|lim| found.len() >= lim) {
                            break;
                        }
                    }
                }
                return Ok(found);
            }
            let prepared_name = self.name.as_ref().map(|w| PreparedPattern::new(w, self.exact));
            let has_shadows = dom.shadow_root_count() != 0;
            let has_labels = std::cell::OnceCell::new();
            let mut layout_cell: Option<std::cell::Ref<'_, Layout>> = None;
            let pseudo_content = PseudoContent::new();
            let aria_owns = AriaOwnsCache::new();
            let mut visited_set = FxHashSet::default();
            let mut hidden_memo: FxHashMap<NodeId, bool> = FxHashMap::default();
            for el in candidates {
                if role_of_str(&dom, el) != Some(&*role) {
                    continue;
                }
                if has_states
                    && !self.role_states_hold(&dom, el, &mut disabled_memo, &mut hidden_chain, &mut selected_cache)
                {
                    continue;
                }
                let layout = layout_cell.get_or_insert_with(|| page.layout());
                let style = layout.style();
                // Check leaf accessible name BEFORE expensive hidden/visibility checks:
                // rejects 99.9% of non-matching elements (e.g. 2,000-row tables) in ~5 ns each.
                let mut name_checked = false;
                if !self.include_hidden {
                    if let Some(ref want) = prepared_name {
                        if let Some(matched) = try_match_leaf_accessible_name(
                            &dom,
                            doc,
                            style,
                            &pseudo_content,
                            has_shadows,
                            &has_labels,
                            el,
                            &role,
                            want,
                        ) {
                            if !matched {
                                continue;
                            }
                            name_checked = true;
                        }
                    }
                }
                if !self.include_hidden {
                    if aria_tree_hidden_memo(&dom, style, el, has_shadows, &mut hidden_memo, &mut hidden_chain) {
                        continue;
                    }
                    let tag = local(&dom, el);
                    let is_select_option = tag == Some("option")
                        && self_and_ancestors(&dom, el).skip(1).any(|a| local(&dom, a) == Some("select"));
                    if !is_select_option
                        && ((tag == Some("optgroup") && closed_select(&dom, el))
                            || !layout.is_visible(&dom, el)
                            || style.has_visibility_hidden_inherited(&dom, el))
                    {
                        continue;
                    }
                }
                if !name_checked {
                    if let Some(ref want) = prepared_name {
                        let names = Names {
                            dom: &dom,
                            layout,
                            doc,
                            visited: RefCell::new(visited_set),
                            pseudo_content: &pseudo_content,
                            chrome: false,
                            aria_owns: &aria_owns,
                        };
                        let got = names.name_for(el, Some(&role), !self.include_hidden);
                        visited_set = names.visited.into_inner();
                        visited_set.clear();
                        if !want.matches_str(&got) {
                            continue;
                        }
                    }
                }
                found.push(el);
                if limit.is_some_and(|lim| found.len() >= lim) {
                    break;
                }
            }
        } else if let Some(want) = &self.label {
            let prepared = PreparedPattern::new(want, self.exact);
            let mask = pyro_dom::select_query::subtree_bits::HAS_LABEL
                | pyro_dom::select_query::subtree_bits::HAS_FORM_CONTROL;
            let _ = dom.walk_filtered(root, mask, |n, _| {
                if let Ok(e) = dom.element(n) {
                    let control =
                        e.is_html() && matches!(&*e.name.local, "input" | "textarea" | "select" | "button");
                    let labelled = e.attr("aria-label").is_some_and(|l| prepared.matches_str(l))
                        || (control && {
                            let lbls = labels(&dom, doc, n);
                            match lbls.as_slice() {
                                [] => false,
                                [one] if !prepared.normalized.is_empty() || prepared.regex.is_some() => {
                                    prepared.matches_text_content(&dom, *one)
                                }
                                _ => {
                                    let parts: Vec<String> = lbls.iter().map(|&l| text_of(&dom, l)).collect();
                                    let joined = normalize(&parts.join(" "));
                                    !joined.is_empty() && prepared.matches_str(&joined)
                                }
                            }
                        });
                    if labelled {
                        found.push(n);
                        if limit.is_some_and(|lim| found.len() >= lim) {
                            return pyro_dom::select_query::WalkControl::Stop;
                        }
                    }
                }
                pyro_dom::select_query::WalkControl::Continue
            });
        } else if let Some(want) = &self.placeholder {
            let prepared = PreparedPattern::new(want, self.exact);
            let _ = dom.walk_filtered(root, pyro_dom::select_query::subtree_bits::HAS_PLACEHOLDER, |n, _| {
                if let Ok(e) = dom.element(n) {
                    if e.is_html()
                        && matches!(&*e.name.local, "input" | "textarea")
                        && e.attr("placeholder").is_some_and(|p| prepared.matches_str(p))
                    {
                        found.push(n);
                        if limit.is_some_and(|lim| found.len() >= lim) {
                            return pyro_dom::select_query::WalkControl::Stop;
                        }
                    }
                }
                pyro_dom::select_query::WalkControl::Continue
            });
        } else if let Some(r) = &self.aria_ref {
            // As Playwright's `aria-ref` engine: the scope is not searched,
            // the ref names the element.
            drop(dom);
            found = super::aria_snapshot::ref_node(page, r).into_iter().collect();
        } else if self.object_id.is_some() || self.backend_node_id.is_some() {
            if let Some((weak_doc, id)) = &self.resolved_node {
                if weak_doc.upgrade().is_some_and(|d| std::ptr::eq(&*d as *const PageDom, page as *const PageDom))
                    && dom.element(*id).is_ok()
                    && dom.is_connected(*id).unwrap_or(false)
                {
                    found.push(*id);
                }
            }
        }
        Ok(found)
    }

    /// Short-circuiting existence check for `Filter::has` / `Filter::has_not`:
    /// stops on the first matching element instead of collecting all matches.
    fn exists_at(&self, page: &PageDom, selectors: &RefCell<SelectorCache>, base: NodeId) -> CdpResult<bool> {
        Ok(!self.resolve_at_limited(page, selectors, base, Some(1))?.is_empty())
    }
}

struct PreparedFilter<'a> {
    filter: &'a Filter,
    has_text: Option<PreparedPattern<'a>>,
    has_not_text: Option<PreparedPattern<'a>>,
}

impl<'a> PreparedFilter<'a> {
    fn new(filter: &'a Filter) -> Self {
        Self {
            filter,
            has_text: filter.has_text.as_ref().map(|p| PreparedPattern::new(p, false)),
            has_not_text: filter.has_not_text.as_ref().map(|p| PreparedPattern::new(p, false)),
        }
    }

    fn keeps_without_has(&self, page: &PageDom, selectors: &RefCell<SelectorCache>, n: NodeId) -> CdpResult<bool> {
        if let Some(want) = self.filter.visible {
            if is_visible(page, n) != want {
                return Ok(false);
            }
        }
        if let Some(inner) = &self.filter.has_not {
            if inner.exists_at(page, selectors, n)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn keeps(&self, page: &PageDom, selectors: &RefCell<SelectorCache>, n: NodeId) -> CdpResult<bool> {
        if self.has_text.is_some() || self.has_not_text.is_some() {
            let dom = page.dom.borrow();
            if self.has_text.as_ref().is_some_and(|p| !p.matches_text_content(&dom, n))
                || self.has_not_text.as_ref().is_some_and(|p| p.matches_text_content(&dom, n))
            {
                return Ok(false);
            }
        }
        if let Some(want) = self.filter.visible {
            if is_visible(page, n) != want {
                return Ok(false);
            }
        }
        for (inner, want) in [(&self.filter.has, true), (&self.filter.has_not, false)] {
            if let Some(inner) = inner {
                if inner.exists_at(page, selectors, n)? != want {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// The one element a strict locator names, or why there is none yet.
fn single(found: &[NodeId], dom: &Dom, locator: &Locator) -> Result<Option<NodeId>, CdpError> {
    match found {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        many => {
            let names: Vec<String> = many
                .iter()
                .take(5)
                .map(|n| {
                    let tag = local(dom, *n).unwrap_or("?");
                    let text = normalize(&text_of(dom, *n));
                    let text: String = text.chars().take(40).collect();
                    format!("<{tag}> {text:?}")
                })
                .collect();
            Err(CdpError::server(format!(
                "strict mode violation: {} matched {} elements: {}",
                locator.describe(),
                many.len(),
                names.join(", ")
            )))
        }
    }
}

fn valid_time_value(value: &str) -> bool {
    let (clock, fraction) = value.split_once('.').map_or((value, None), |(clock, fraction)| (clock, Some(fraction)));
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) || (fraction.is_some() && parts.len() != 3) {
        return false;
    }
    if !parts.iter().enumerate().all(|(i, part)| {
        part.len() == 2
            && part.bytes().all(|b| b.is_ascii_digit())
            && part.parse::<u8>().is_ok_and(|n| n < if i == 0 { 24 } else { 60 })
    }) {
        return false;
    }
    fraction.is_none_or(|part| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
}

fn fillable(dom: &Dom, id: NodeId) -> bool {
    match local(dom, id) {
        Some("textarea") => attr(dom, id, "readonly").is_none(),
        Some("input") => {
            let ty = attr(dom, id, "type").unwrap_or("").to_ascii_lowercase();
            matches!(ty.as_str(), "" | "text" | "email" | "password" | "search" | "tel" | "url" | "number" | "time")
                && attr(dom, id, "readonly").is_none()
        }
        _ => attr(dom, id, "contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false")),
    }
}

fn disabled(dom: &Dom, id: NodeId) -> bool {
    dom.is_disabled(id).unwrap_or(false) || attr(dom, id, "aria-disabled") == Some("true")
}

fn is_content_editable(dom: &Dom, id: NodeId) -> bool {
    for a in self_and_ancestors(dom, id) {
        if let Some(v) = attr(dom, a, "contenteditable") {
            return !v.eq_ignore_ascii_case("false");
        }
    }
    false
}

fn is_editable(dom: &Dom, id: NodeId) -> bool {
    if disabled(dom, id) || attr(dom, id, "readonly").is_some() || attr(dom, id, "aria-readonly") == Some("true") {
        return false;
    }
    matches!(local(dom, id), Some("input" | "textarea" | "select"))
        || is_content_editable(dom, id)
        || matches!(attr(dom, id, "role"), Some("textbox" | "searchbox" | "combobox" | "spinbutton"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Checked {
    Yes,
    No,
    Mixed,
}

impl Serialize for Checked {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Checked::Yes => serializer.serialize_bool(true),
            Checked::No => serializer.serialize_bool(false),
            Checked::Mixed => serializer.serialize_str("mixed"),
        }
    }
}

impl Checked {
    fn to_json(self) -> Value {
        match self {
            Checked::Yes => json!(true),
            Checked::No => json!(false),
            Checked::Mixed => json!("mixed"),
        }
    }
}

/// Playwright's `getChecked`: the checkedness of a native checkbox/radio,
/// else `aria-checked` on the roles that take it (`mixed` only when
/// `allow_mixed`); `None` for anything else.
fn checked_state(dom: &Dom, id: NodeId, allow_mixed: bool) -> Option<Checked> {
    let native = local(dom, id) == Some("input")
        && attr(dom, id, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"));
    let indeterminate = || dom.control_state(id).ok().flatten().is_some_and(|c| c.indeterminate);
    if allow_mixed && local(dom, id) == Some("input") && indeterminate() {
        return Some(Checked::Mixed);
    }
    if native {
        return Some(if dom.checked(id).unwrap_or(false) { Checked::Yes } else { Checked::No });
    }
    let role = role_of_str(dom, id)?;
    if !matches!(
        role,
        "checkbox" | "menuitemcheckbox" | "option" | "radio" | "switch" | "menuitemradio" | "treeitem"
    ) {
        return None;
    }
    Some(match attr(dom, id, "aria-checked") {
        Some("true") => Checked::Yes,
        Some("mixed") if allow_mixed => Checked::Mixed,
        _ => Checked::No,
    })
}

fn contains(dom: &Dom, ancestor: NodeId, mut node: NodeId) -> bool {
    loop {
        if node == ancestor {
            return true;
        }
        match dom.parent(node).ok().flatten() {
            Some(p) => node = p,
            None => return false,
        }
    }
}

/// Visible box with area, in viewport coordinates.
fn visible_box(page: &PageDom, id: NodeId) -> Option<pyro_dom::layout::Rect> {
    let dom = page.dom.borrow();
    let layout = page.layout();
    if layout.in_hidden_contents(&dom, id) {
        return None;
    }
    layout.client_rect(&dom, id).filter(|r| r.width > 0.0 && r.height > 0.0)
}

/// Playwright's `isVisible` semantics (`isElementVisible`): a box with an
/// area, `visibility: visible` (an element under `visibility: hidden` or
/// `collapse` is not), a `display: contents` element through its children.
/// The `visible()` filter, `read("visible")`, the visible/hidden checks and
/// the actions' visible check use it.
fn is_visible(page: &PageDom, id: NodeId) -> bool {
    let layout = page.layout();
    super::aria_snapshot::box_visible(&page.dom.borrow(), &layout, id)
}

fn act(
    page: &Rc<PageDom>,
    id: NodeId,
    action: Action,
    value: &str,
    opts: PointerOpts,
    page_quiet: bool,
    quiet_handles: &mut Option<(Weak<PageDom>, u32)>,
) -> Attempt {
    // Single DOM borrow fuses attachment check, visibility + rect check, and
    // enabled check to avoid repeated RefCell borrows on every action.
    let precheck_err = {
        let dom = page.dom.borrow();
        if dom.root_node(id, true).ok() != Some(page.document()) {
            Some("element is detached".to_owned())
        } else {
            let layout = page.layout();
            let rect = layout.client_rect(&dom, id);
            let has_area = rect.is_some_and(|r| r.width > 0.0 && r.height > 0.0);
            let visible_ok =
                has_area && (opts.force || super::aria_snapshot::box_visible_with_rect(&dom, &layout, id, rect));
            if !visible_ok {
                let detail = match rect {
                    Some(r) => format!(" (box {:.1},{:.1} {:.1}x{:.1})", r.x, r.y, r.width, r.height),
                    None => " (not rendered)".into(),
                };
                Some(format!("element is not visible{detail}"))
            } else if action.needs_enabled() && !opts.force && disabled(&dom, id) {
                Some("element is disabled".to_owned())
            } else {
                None
            }
        }
    };
    if let Some(reason) = precheck_err {
        return Attempt::Retry(reason);
    }
    match action {
        Action::Check | Action::Uncheck => {
            let Some(checked) = checked_state(&page.dom.borrow(), id, false) else {
                return Attempt::Retry("element is not a checkbox or radio button".into());
            };
            if (checked == Checked::Yes) == (action == Action::Check) {
                return Attempt::Done(json!({}));
            }
            click(page, check_pointer_target(page, id, opts), opts, page_quiet, quiet_handles)
        }
        Action::Click => click(page, id, opts, page_quiet, quiet_handles),
        Action::Press => {
            // Checked when the step was read (`ActParams::step`).
            let Ok(keys) = super::keyboard::chord(value, opts.modifiers) else {
                return Attempt::Retry(format!("Unknown key: {value:?}"));
            };
            if input::key_target(page) != Some(id) {
                input::script_focus(page, id);
            }
            for (kind, k) in keys {
                input::dispatch_key(page, kind, &k);
            }
            Attempt::Done(json!({}))
        }
        Action::Focus => {
            input::driver_focus(page, id);
            Attempt::Done(json!({}))
        }
        Action::Blur => {
            input::script_blur(page, id);
            Attempt::Done(json!({}))
        }
        Action::Hover => pointer(page, id, Pointer::Hover, opts, page_quiet, quiet_handles),
        Action::DblClick => pointer(page, id, Pointer::DblClick, opts, page_quiet, quiet_handles),
        Action::Wheel => pointer(page, id, Pointer::Wheel, opts, page_quiet, quiet_handles),
        Action::Upload | Action::DropFiles | Action::Drag => unreachable!("handled by the host"),
        Action::Type => {
            if input::key_target(page) != Some(id) {
                input::script_focus(page, id);
            }
            // As Playwright's `keyboard.type`: a key press for each character
            // a key of its layout types, the rest inserted as text.
            for c in value.chars() {
                match super::keyboard::type_char(c, opts.modifiers) {
                    Some(keys) => {
                        for (kind, k) in keys {
                            input::dispatch_key(page, kind, &k);
                        }
                    }
                    None => input::insert_text(page, c.encode_utf8(&mut [0; 4])),
                }
            }
            Attempt::Done(json!({}))
        }
        Action::Fill => {
            let is_control = {
                let dom = page.dom.borrow();
                if !fillable(&dom, id) {
                    return Attempt::Retry("element is not editable".into());
                }
                matches!(local(&dom, id), Some("input" | "textarea"))
            };
            input::script_focus(page, id);
            {
                let dom = page.dom.borrow();
                if dom.root_node(id, true).ok() != Some(page.document())
                    || dom.focused(page.document()).ok().flatten() != Some(id)
                {
                    return Attempt::RetrySoon("the control changed during focus".into());
                }
            }
            if page.dom.borrow().input_type(id).ok() == Some(pyro_dom::forms::InputType::Time) {
                if !value.is_empty() && !valid_time_value(value) {
                    return Attempt::Retry("malformed time value".into());
                }
                if let Err(error) = page.dom.borrow_mut().set_value(id, value) {
                    return Attempt::Retry(format!("{error:?}"));
                }
                input::fire_simple(page, id, "input", true, false);
                input::fire_user_change(page, id);
                return Attempt::Done(json!({}));
            }
            if is_control {
                let _ = page.dom.borrow_mut().set_selection_range(id, 0, u32::MAX);
            } else {
                pyro_webapi::editing::select_all(page, id);
            }
            // Empty text deletes the selection (Input.insertText semantics).
            input::insert_text(page, value);
            Attempt::Done(json!({}))
        }
    }
}

/// Visually hidden native controls can expose their visible associated label.
/// Other pointer failures (including overlays) still use the original control.
fn check_pointer_target(page: &Rc<PageDom>, id: NodeId, opts: PointerOpts) -> NodeId {
    if opts.force || opts.position.is_some() {
        return id;
    }
    let native = {
        let dom = page.dom.borrow();
        local(&dom, id) == Some("input")
            && matches!(
                dom.input_type(id).ok(),
                Some(pyro_dom::forms::InputType::Checkbox | pyro_dom::forms::InputType::Radio)
            )
    };
    if !native {
        return id;
    }
    super::dom::reveal(page, id);
    let Some(rect) = visible_box(page, id) else { return id };
    if clipped_box(page, id, rect).is_some() {
        return id;
    }
    let associated = labels(&page.dom.borrow(), page.document(), id);
    associated.into_iter().find(|label| visible_box(page, *label).is_some()).unwrap_or(id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pointer {
    Click,
    DblClick,
    Hover,
    Wheel,
}

/// Scrolls the element into view, checks that its center receives pointer
/// events, then dispatches move, press and release there.
fn click(
    page: &Rc<PageDom>,
    id: NodeId,
    opts: PointerOpts,
    page_quiet: bool,
    quiet_handles: &mut Option<(Weak<PageDom>, u32)>,
) -> Attempt {
    pointer(page, id, Pointer::Click, opts, page_quiet, quiet_handles)
}

/// The `buttons` bit of a button while it is held.
fn buttons_mask(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        MouseButton::Back => 8,
        MouseButton::Forward => 16,
        MouseButton::None => 0,
    }
}

/// The part of the element's box inside the viewport and inside each
/// overflow-clipping ancestor (what Playwright aims at: the center of the
/// visible part, not of the whole box), or `None` when nothing shows.
fn clipped_box(page: &PageDom, id: NodeId, rect: pyro_dom::layout::Rect) -> Option<pyro_dom::layout::Rect> {
    page.layout().visible_client_rect(&page.dom.borrow(), id, rect)
}

/// The part of `rect` inside the viewport, when it covers at least about a
/// pixel (Playwright's quads with an area above 0.99).
fn in_viewport(page: &PageDom, rect: pyro_dom::layout::Rect) -> Option<pyro_dom::layout::Rect> {
    let layout = page.layout();
    let (w, h) = (layout.inner_width() as f64, layout.inner_height() as f64);
    let (x0, y0) = (rect.x.max(0.0), rect.y.max(0.0));
    let (x1, y1) = ((rect.x + rect.width).min(w), (rect.y + rect.height).min(h));
    (x1 > x0 && y1 > y0 && (x1 - x0) * (y1 - y0) > 0.99).then(|| pyro_dom::layout::Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// Where a pointer action lands, once the element is revealed: `position`
/// from its top-left, else the center of its visible part; checked to
/// receive pointer events there unless `force`.
fn pointer_target(page: &Rc<PageDom>, id: NodeId, opts: PointerOpts) -> Result<(f64, f64), Attempt> {
    super::dom::reveal(page, id);
    let Some(rect) = visible_box(page, id) else { return Err(Attempt::Retry("element is not visible".into())) };
    let (x, y) = match opts.position {
        Some((dx, dy)) => (rect.x + dx, rect.y + dy),
        None => {
            // As Playwright with `force`: the center of the element's box
            // where it meets the viewport, whatever clips it (a visually
            // hidden control's `clip: rect(0 0 0 0)` or `clip-path`).
            let shown = if opts.force { in_viewport(page, rect) } else { clipped_box(page, id, rect) };
            let Some(shown) = shown else {
                let layout = page.layout();
                return Err(Attempt::Retry(format!(
                    "element is outside the viewport (box {:.1},{:.1} {:.1}x{:.1}; viewport {}x{})",
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    layout.inner_width(),
                    layout.inner_height()
                )));
            };
            (shown.x + shown.width / 2.0, shown.y + shown.height / 2.0)
        }
    };
    if opts.force {
        return Ok((x, y));
    }
    match pyro_webapi::layout_api::hit_test(page, x, y) {
        Some(hit) if contains(&page.dom.borrow(), id, hit) => Ok((x, y)),
        Some(hit) => {
            let tag = local(&page.dom.borrow(), hit).unwrap_or("?").to_owned();
            // A transient pointer block (e.g. a virtual list while scrolling)
            // needs time, not another scroll that can dismiss its popover.
            let hit_testable = page.layout().style().is_hit_testable(&page.dom.borrow(), id);
            if opts.position.is_none() && hit_testable && super::dom::reveal_past_interception(page, id) {
                // A cover that stays (an overlay) keeps reporting what it is, as Playwright's log does.
                return Err(Attempt::RetrySoon(format!("<{tag}> intercepts pointer events (target scrolled, retrying)")));
            }
            Err(Attempt::Retry(format!("<{tag}> intercepts pointer events")))
        }
        None => Err(Attempt::Retry(format!(
            "element is outside the viewport (nothing is hit at {x:.1},{y:.1}; box {:.1},{:.1} {:.1}x{:.1})",
            rect.x, rect.y, rect.width, rect.height
        ))),
    }
}

/// The mouse events of a pointer action: kind, button, click count.
fn pointer_events(what: Pointer, button: MouseButton) -> Vec<(MouseKind, MouseButton, u32)> {
    let press = |count| [(MouseKind::Pressed, button, count), (MouseKind::Released, button, count)];
    let mut events = vec![(MouseKind::Moved, MouseButton::None, 0)];
    match what {
        Pointer::Hover => {}
        Pointer::Wheel => events.push((MouseKind::Wheel, MouseButton::None, 0)),
        Pointer::Click => events.extend(press(1)),
        Pointer::DblClick => {
            events.extend(press(1));
            events.extend(press(2));
        }
    }
    events
}

fn pointer_stability(
    page: &Rc<PageDom>,
    id: NodeId,
    opts: PointerOpts,
    page_quiet: bool,
    quiet_handles: &Option<(Weak<PageDom>, u32)>,
) -> PointerStability {
    let provably_stationary = if opts.force {
        false
    } else if page_quiet
        && page.moving_animation_frame_interval().is_none()
        && !pyro_webapi::smooth_scroll::running(page)
        && !page.owed_resize_observer_work()
    {
        match window_handles_issued(page) {
            // Initial handle counters (next_handle=1, next_frame_handle=1):
            // script has never scheduled a timer or requestAnimationFrame.
            Some(2) => true,
            Some(h) => quiet_handles
                .as_ref()
                .is_some_and(|(w, qh)| *qh == h && w.upgrade().is_some_and(|p| Rc::ptr_eq(&p, page))),
            None => false,
        }
    } else {
        false
    };
    if provably_stationary {
        if let Some(rect) = visible_box(page, id) {
            return PointerStability::already_stable(rect);
        }
    }
    PointerStability::before_move()
}

fn pointer(
    page: &Rc<PageDom>,
    id: NodeId,
    what: Pointer,
    opts: PointerOpts,
    page_quiet: bool,
    quiet_handles: &mut Option<(Weak<PageDom>, u32)>,
) -> Attempt {
    let (x, y) = match pointer_target(page, id, opts) {
        Ok(p) => p,
        Err(retry) => return retry,
    };
    let m = MouseInput {
        x,
        y,
        delta_x: opts.delta.0,
        delta_y: opts.delta.1,
        modifiers: opts.modifiers,
        ..MouseInput::default()
    };
    // Hover-dependent layout (a tooltip the move hid, a menu it opened) can
    // shift the element between events: a move or press goes where it is
    // then; a wheel where the pointer is, and a release there too unless the
    // pressed element moved away from under it (see `At::Release`).
    let events = pointer_events(what, opts.button).into_iter().map(|(kind, button, count)| {
        let at = match kind {
            MouseKind::Moved | MouseKind::Pressed => At::Element,
            MouseKind::Released => At::Release,
            _ => At::Here,
        };
        let buttons = if kind == MouseKind::Pressed { buttons_mask(button) } else { 0 };
        Input::Mouse { kind, button, buttons, count, at }
    });
    let mut sequence = Sequence::new(page, id, opts, m, events);
    sequence.cached_target = CachedTarget::capture(page, (x, y));
    if matches!(what, Pointer::Click | Pointer::DblClick | Pointer::Hover) {
        sequence.stability = Some(pointer_stability(page, id, opts, page_quiet, quiet_handles));
    }
    start_with(sequence, page_quiet, quiet_handles)
}

fn start_with(mut seq: Sequence, page_quiet: bool, quiet_handles: &mut Option<(Weak<PageDom>, u32)>) -> Attempt {
    match seq.advance(page_quiet, quiet_handles) {
        Ok(Some(value)) => Attempt::Done(value),
        Ok(None) => Attempt::Continue(Box::new(seq)),
        Err(reason) => Attempt::Retry(reason),
    }
}

/// A `mouse` step: the events of `page.mouse.*` at viewport coordinates.
/// A move with `steps` walks from the current position in equal parts.
fn mouse_step(
    page: &Rc<PageDom>,
    action: MouseAction,
    x: Option<f64>,
    y: Option<f64>,
    opts: PointerOpts,
    steps: u32,
) -> Attempt {
    let (x0, y0) = input::pointer_position(page).unwrap_or((0.0, 0.0));
    let (x, y) = (x.unwrap_or(x0), y.unwrap_or(y0));
    let mut m = MouseInput {
        x,
        y,
        delta_x: opts.delta.0,
        delta_y: opts.delta.1,
        modifiers: opts.modifiers,
        ..MouseInput::default()
    };
    // Buttons stay held between steps (`down`, `move`, `up` drags).
    m.buttons = input::pointer_buttons(page);
    let send = |m: &MouseInput, kind: MouseKind| input::dispatch_mouse(page, kind, m).map_err(Attempt::Retry);
    let events = match action {
        MouseAction::Move => {
            let steps = steps.max(1);
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                m.x = x0 + (x - x0) * t;
                m.y = y0 + (y - y0) * t;
                if let Err(retry) = send(&m, MouseKind::Moved) {
                    return retry;
                }
            }
            return Attempt::Done(json!({}));
        }
        MouseAction::Down => vec![(MouseKind::Pressed, opts.button, 1)],
        MouseAction::Up => vec![(MouseKind::Released, opts.button, 1)],
        MouseAction::Click => pointer_events(Pointer::Click, opts.button),
        MouseAction::DblClick => pointer_events(Pointer::DblClick, opts.button),
        MouseAction::Wheel => vec![(MouseKind::Wheel, MouseButton::None, 0)],
    };
    for (kind, button, count) in events {
        m.button = button;
        match kind {
            MouseKind::Pressed => m.buttons |= buttons_mask(button),
            MouseKind::Released => m.buttons &= !buttons_mask(button),
            _ => {}
        }
        m.click_count = count;
        if let Err(retry) = send(&m, kind) {
            return retry;
        }
    }
    Attempt::Done(json!({}))
}

/// A `keyboard` step: a key press (or chord), or text typed key by key, at
/// the focused element (`press` and `type` of `page.keyboard`).
fn keyboard_step(page: &Rc<PageDom>, press: Option<&str>, text: Option<&str>, modifiers: input::Modifiers) -> Attempt {
    if let Some(key) = press {
        // Checked when the step was read (`KeyboardParams::step`).
        let Ok(keys) = super::keyboard::chord(key, modifiers) else {
            return Attempt::Retry(format!("Unknown key: {key:?}"));
        };
        for (kind, k) in keys {
            input::dispatch_key(page, kind, &k);
        }
    }
    for c in text.unwrap_or_default().chars() {
        match super::keyboard::type_char(c, modifiers) {
            Some(keys) => {
                for (kind, k) in keys {
                    input::dispatch_key(page, kind, &k);
                }
            }
            None => input::insert_text(page, c.encode_utf8(&mut [0; 4])),
        }
    }
    Attempt::Done(json!({}))
}

/// Sets the files of an `<input type=file>`, then `input` and `change`.
fn upload(page: &Rc<PageDom>, id: NodeId, files: &[UploadFile]) -> Attempt {
    if let Some(why) = not_a_file_input(page, id) {
        return Attempt::Retry(why.into());
    }
    if disabled(&page.dom.borrow(), id) {
        return Attempt::Retry("element is disabled".into());
    }
    if let Err(e) = set_file_input(page, id, files) {
        return Attempt::Retry(e);
    }
    Attempt::Done(json!({ "files": files.len() }))
}

fn drop_files(page: &Rc<PageDom>, id: NodeId, files: &[UploadFile]) -> Attempt {
    let (x, y) = match pointer_target(page, id, PointerOpts::default()) {
        Ok(point) => point,
        Err(retry) => return retry,
    };
    let now = now_ms();
    let entries: Vec<_> = files
        .iter()
        .map(|file| pyro_webapi::file::FileEntry {
            name: file.name.clone(),
            mime: file.mime.clone(),
            bytes: bytes::Bytes::from(file.bytes.clone()),
            last_modified: file.last_modified.unwrap_or(now),
        })
        .collect();
    let data = input::DragData { items: Vec::new(), drag_operations_mask: 1, from_source: false };
    for kind in [input::DragKind::Enter, input::DragKind::Over, input::DragKind::Drop] {
        if let Err(error) = input::dispatch_drag_files(page, kind, x, y, &data, &entries, input::Modifiers::default()) {
            return Attempt::Retry(error);
        }
    }
    Attempt::Done(json!({ "files": files.len() }))
}

/// Drags `from` onto `to`. A native drag source (draggable, link, image)
/// gets HTML drag and drop: dragstart on the move, then dragenter/dragover
/// and drop on the target. Anything else gets pointer events with the
/// button held, as pointer-based drag libraries expect.
fn drag(
    page: &Rc<PageDom>,
    from: NodeId,
    to: NodeId,
    page_quiet: bool,
    quiet_handles: &mut Option<(Weak<PageDom>, u32)>,
) -> Attempt {
    let (x0, y0) = match pointer_target(page, from, PointerOpts::default()) {
        Ok(p) => p,
        Err(retry) => return retry,
    };
    let Some(target) = visible_box(page, to) else { return Attempt::Retry("drop target is not visible".into()) };
    let (x1, y1) = (target.x + target.width / 2.0, target.y + target.height / 2.0);
    let m = MouseInput { x: x0, y: y0, ..MouseInput::default() };
    // Resolve `Moved` and `Pressed` against `from` after stability checks, then
    // reveal `to` once `Pressed` has landed (`Sequence::advance`).
    let events = [
        Input::Mouse { kind: MouseKind::Moved, button: MouseButton::None, buttons: 0, count: 0, at: At::Element },
        Input::Mouse { kind: MouseKind::Pressed, button: MouseButton::Left, buttons: 1, count: 1, at: At::Element },
    ];
    let mut seq = Sequence::new(page, from, PointerOpts::default(), m, events);
    seq.cached_target = CachedTarget::capture(page, (x0, y0));
    seq.stability = Some(pointer_stability(page, from, PointerOpts::default(), page_quiet, quiet_handles));
    seq.drag = Some(DragSeq { to, x0, y0, x1, y1, native: None });
    start_with(seq, page_quiet, quiet_handles)
}

fn expect(
    page: &PageDom,
    found: &[NodeId],
    locator: &Locator,
    assert: Assert,
    expected: &Value,
    not: bool,
    property: Option<&str>,
    ignore_case: bool,
    use_inner_text: bool,
) -> CdpResult<Attempt> {
    let dom = page.dom.borrow();
    let (holds, actual) = match assert {
        Assert::Css
        | Assert::Attribute
        | Assert::Description
        | Assert::Focused
        | Assert::Name
        | Assert::Enabled
        | Assert::Class
        | Assert::ContainsClass
        | Assert::Id
        | Assert::Role
        | Assert::Editable
        | Assert::Empty
        | Assert::InViewport => {
            let Some(el) = single(found, &dom, locator)? else {
                return Ok(Attempt::Retry(format!("{} matched no element", locator.describe())));
            };
            match assert {
                Assert::Css => {
                    let property = property.ok_or_else(|| CdpError::invalid_params("css needs a property"))?;
                    let have = page.layout().computed_style_value(&dom, el, &css_property(property));
                    let ok = match expected {
                        Value::String(want) => {
                            if ignore_case { have.eq_ignore_ascii_case(want) } else { have == *want }
                        }
                        _ => check_regex(expected, "css")?.matches_raw(&have),
                    };
                    (ok, json!(have))
                }
                Assert::Attribute | Assert::Description => {
                    let have = if assert == Assert::Attribute {
                        let property =
                            property.ok_or_else(|| CdpError::invalid_params("attribute needs a property"))?;
                        attr(&dom, el, property).map(str::to_owned)
                    } else {
                        let described = id_refs(&dom, page.document(), el, "aria-describedby")
                            .filter(|ids| !ids.is_empty())
                            .map(|ids| {
                                ids.into_iter()
                                    .filter_map(|id| dom.text_content(id).ok().flatten())
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            });
                        Some(normalize(
                            &described
                                .or_else(|| attr(&dom, el, "aria-description").map(str::to_owned))
                                .or_else(|| attr(&dom, el, "title").map(str::to_owned))
                                .unwrap_or_default(),
                        ))
                    };
                    let holds = if expected.is_null() {
                        have.is_none()
                    } else if assert == Assert::Attribute && expected.as_bool() == Some(true) {
                        have.is_some()
                    } else {
                        match expected {
                            Value::String(want) => have.as_deref().is_some_and(|value| {
                                if assert == Assert::Attribute {
                                    if ignore_case { value.eq_ignore_ascii_case(want) } else { value == want }
                                } else {
                                    let (a, b) = (normalize(value), normalize(want));
                                    if ignore_case { a.to_lowercase() == b.to_lowercase() } else { a == b }
                                }
                            }),
                            _ => {
                                let pattern = check_regex(expected, "attribute")?;
                                have.as_deref().is_some_and(|value| {
                                    if assert == Assert::Attribute {
                                        pattern.matches_raw(value)
                                    } else {
                                        pattern.matches(value, true)
                                    }
                                })
                            }
                        }
                    };
                    (holds, json!(have))
                }
                Assert::Focused => {
                    let focused = dom.focused(page.document()).ok().flatten() == Some(el);
                    (focused == expected.as_bool().unwrap_or(true), json!(focused))
                }
                Assert::Enabled => {
                    let enabled = !disabled(&dom, el);
                    (enabled == expected.as_bool().unwrap_or(true), json!(enabled))
                }
                Assert::Editable => {
                    let editable = is_editable(&dom, el);
                    (editable == expected.as_bool().unwrap_or(true), json!(editable))
                }
                Assert::Empty => {
                    let empty = match local(&dom, el) {
                        Some("input" | "textarea") => dom.value(el).unwrap_or_default().is_empty(),
                        _ => dom
                            .for_each_text_in(el, |t| {
                                if t.trim().is_empty() {
                                    std::ops::ControlFlow::Continue(())
                                } else {
                                    std::ops::ControlFlow::Break(false)
                                }
                            })
                            .is_none(),
                    };
                    (empty == expected.as_bool().unwrap_or(true), json!(empty))
                }
                Assert::Class => {
                    let have = attr(&dom, el, "class").unwrap_or("");
                    let ok = match expected {
                        Value::String(want) => {
                            if ignore_case { have.eq_ignore_ascii_case(want) } else { have == want }
                        }
                        _ => check_regex(expected, "class")?.matches_raw(have),
                    };
                    (ok, json!(have))
                }
                Assert::ContainsClass => {
                    let have = attr(&dom, el, "class").unwrap_or("");
                    let want = expected.as_str().ok_or_else(|| CdpError::invalid_params("containsClass needs a string"))?;
                    let ok = want.split_whitespace().all(|c| have.split_whitespace().any(|t| t == c));
                    (ok, json!(have))
                }
                Assert::Id => {
                    let have = attr(&dom, el, "id").unwrap_or("");
                    let ok = match expected {
                        Value::String(want) => {
                            if ignore_case { have.eq_ignore_ascii_case(want) } else { have == want }
                        }
                        _ => check_regex(expected, "id")?.matches_raw(have),
                    };
                    (ok, json!(have))
                }
                Assert::Role => {
                    let have = role_of_str(&dom, el).unwrap_or("");
                    let want = expected.as_str().ok_or_else(|| CdpError::invalid_params("role needs a string"))?;
                    (have.eq_ignore_ascii_case(want), json!(have))
                }
                Assert::InViewport => {
                    let min_ratio = expected.as_f64().unwrap_or(0.0);
                    let layout = page.layout();
                    let ratio = layout.client_rect(&dom, el).map_or(0.0, |r| {
                        let area = r.width * r.height;
                        if area <= 0.0 {
                            return 0.0;
                        }
                        let vw = layout.inner_width() as f64;
                        let vh = layout.inner_height() as f64;
                        let w = ((r.x + r.width).min(vw) - r.x.max(0.0)).max(0.0);
                        let h = ((r.y + r.height).min(vh) - r.y.max(0.0)).max(0.0);
                        (w * h) / area
                    });
                    (ratio > 0.0 && ratio > min_ratio - 1e-9, json!(ratio))
                }
                _ => {
                    let have = accessible_name(&dom, &page.layout(), page.document(), el);
                    let ok = match expected {
                        Value::String(want) => {
                            let w = normalize(want);
                            if ignore_case {
                                if have.is_ascii() && w.is_ascii() {
                                    have.eq_ignore_ascii_case(&w)
                                } else {
                                    have.to_lowercase() == w.to_lowercase()
                                }
                            } else {
                                have == w
                            }
                        }
                        _ => check_regex(expected, "name")?.matches(&have, false),
                    };
                    (ok, json!(have))
                }
            }
        }
        Assert::Attached => {
            let attached = !found.is_empty();
            (attached == expected.as_bool().unwrap_or(true), json!(attached))
        }
        Assert::Count => {
            let want = expected.as_u64().ok_or_else(|| CdpError::invalid_params("count needs a number"))?;
            (found.len() as u64 == want, json!(found.len()))
        }
        Assert::Visible | Assert::Hidden => {
            let el = if found.is_empty() { None } else { single(found, &dom, locator)? };
            drop(dom);
            let visible = el.is_some_and(|el| is_visible(page, el));
            (visible == (assert == Assert::Visible), json!(visible))
        }
        Assert::Text | Assert::ContainsText | Assert::Value | Assert::Checked => {
            let Some(el) = single(found, &dom, locator)? else {
                return Ok(Attempt::Retry(format!("{} matched no element", locator.describe())));
            };
            match assert {
                Assert::Checked => {
                    let Some(checked) = checked_state(&dom, el, true) else {
                        return Ok(Attempt::Retry("element is not a checkbox or radio button".into()));
                    };
                    let want = match expected {
                        Value::Null => Checked::Yes,
                        Value::Bool(true) => Checked::Yes,
                        Value::Bool(false) => Checked::No,
                        Value::String(s) if s == "mixed" => Checked::Mixed,
                        _ => return Err(CdpError::invalid_params("checked expects true, false or \"mixed\"")),
                    };
                    (checked == want, checked.to_json())
                }
                // A `{"regex"}` expected value is tested as Playwright's
                // `toHaveValue(re)` (the raw value) and `toHaveText(re)` /
                // `toContainText(re)` (the whitespace-normalized text).
                Assert::Value => {
                    let have = dom.value(el).unwrap_or_default();
                    let ok = match expected {
                        Value::String(want) => {
                            if ignore_case {
                                if have.is_ascii() && want.is_ascii() {
                                    have.eq_ignore_ascii_case(want)
                                } else {
                                    have.to_lowercase() == want.to_lowercase()
                                }
                            } else {
                                have == *want
                            }
                        }
                        _ => check_regex(expected, "value")?.matches_raw(&have),
                    };
                    (ok, json!(have))
                }
                _ => {
                    let raw = if use_inner_text {
                        dom.inner_text(page.layout().style(), el)
                            .unwrap_or_else(|_| dom.text_content(el).ok().flatten().unwrap_or_default())
                    } else {
                        text_of(&dom, el)
                    };
                    let have = normalize(&raw);
                    let ok = match expected {
                        Value::String(want) if assert == Assert::Text => {
                            let w = normalize(want);
                            if ignore_case {
                                if have.is_ascii() && w.is_ascii() {
                                    have.eq_ignore_ascii_case(&w)
                                } else {
                                    have.to_lowercase() == w.to_lowercase()
                                }
                            } else {
                                have == w
                            }
                        }
                        Value::String(want) => {
                            let w = normalize(want);
                            if ignore_case {
                                if have.is_ascii() && w.is_ascii() {
                                    contains_ascii_icase(&have, &w.to_ascii_lowercase())
                                } else {
                                    have.to_lowercase().contains(&w.to_lowercase())
                                }
                            } else {
                                have.contains(&w)
                            }
                        }
                        _ => check_regex(expected, "text")?.matches(&have, false),
                    };
                    (ok, json!(have))
                }
            }
        }
    };
    Ok(if holds != not {
        Attempt::Done(json!({ "actual": actual }))
    } else {
        Attempt::Retry(format!("expected {}{:?} {expected}, got {actual}", if not { "not " } else { "" }, assert))
    })
}

/// A check's `{"regex": "...", "flags": "i"}` expected value.
fn check_regex(expected: &Value, what: &str) -> CdpResult<Pattern> {
    match expected {
        Value::Object(map) => {
            if let Some(Value::String(regex)) = map.get("regex") {
                let flags = match map.get("flags") {
                    None => Some(""),
                    Some(Value::String(f)) => Some(f.as_str()),
                    _ => None,
                };
                if let Some(flags) = flags {
                    let only_known = map.len() == 1 || (map.len() == 2 && map.contains_key("flags"));
                    if only_known {
                        let compiled = compile_regex_cached(regex, flags).map_err(CdpError::invalid_params)?;
                        return Ok(Pattern { text: regex.clone(), compiled: Some(compiled) });
                    }
                }
            }
            serde_json::from_value(expected.clone()).map_err(|e| CdpError::invalid_params(e.to_string()))
        }
        _ => Err(CdpError::invalid_params(format!("{what} needs a string or a {{\"regex\"}} pattern"))),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GotoParams {
    url: String,
    /// `load` (default) or `domcontentloaded`.
    wait_until: Option<String>,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActParams {
    locator: Locator,
    action: String,
    #[serde(default)]
    value: String,
    /// Wait for the requests the action started (default: true in `Pyro.run`).
    settle: Option<bool>,
    /// `drag`: the drop target.
    to: Option<Locator>,
    /// `upload`: inline files; else `value` is a path (several: one per line).
    #[serde(default)]
    files: Vec<UploadParams>,
    /// `click`, `dblclick`: `left` (default), `right` or `middle`.
    button: Option<String>,
    /// `click`, `dblclick`, `hover`, `wheel`: where on the element, as an
    /// offset from its top-left (default: the center of its visible part).
    position: Option<Position>,
    /// `click`, `dblclick`, `hover`, `wheel`: skip the hit test and the
    /// enabled check.
    #[serde(default)]
    force: bool,
    /// `wheel`: the delta.
    delta_x: Option<f64>,
    delta_y: Option<f64>,
    /// Pointer actions: modifier keys held (`Shift`, `Control`, `Alt`, `Meta`, `ControlOrMeta`).
    #[serde(default)]
    modifiers: Vec<String>,
    timeout: Option<u64>,
}

/// `{"x": 5, "y": 7}`.
#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
struct Position {
    x: f64,
    y: f64,
}

/// `{"mouse": {"action": "click", "x": 10, "y": 20}}`: `page.mouse.*` at
/// viewport coordinates. `move` takes `steps` (intermediate moves);
/// `down`/`up` take `button`; `wheel` takes `deltaX`/`deltaY`; `down`, `up`
/// and `wheel` act at the current position unless given `x` and `y`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MouseParams {
    action: String,
    x: Option<f64>,
    y: Option<f64>,
    button: Option<String>,
    delta_x: Option<f64>,
    delta_y: Option<f64>,
    steps: Option<u32>,
    /// Modifier keys held (`Shift`, `Control`, `Alt`, `Meta`, `ControlOrMeta`).
    #[serde(default)]
    modifiers: Vec<String>,
    /// Wait for the requests the action started (default: true).
    settle: Option<bool>,
    timeout: Option<u64>,
}

/// `{"keyboard": {"press": "Escape"}}` or `{"keyboard": {"type": "abc"}}`:
/// keys at the focused element.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KeyboardParams {
    press: Option<String>,
    #[serde(rename = "type")]
    text: Option<String>,
    /// Modifier keys held (`Shift`, `Control`, `Alt`, `Meta`, `ControlOrMeta`).
    #[serde(default)]
    modifiers: Vec<String>,
    /// Wait for the requests the keys started (default: true).
    settle: Option<bool>,
    timeout: Option<u64>,
}

impl KeyboardParams {
    fn step(self, default_settle: Settle) -> CdpResult<(Step, Option<u64>)> {
        if self.press.is_some() == self.text.is_some() {
            return Err(CdpError::invalid_params("keyboard needs exactly one of press or type"));
        }
        if let Some(key) = self.press.as_deref().and_then(super::keyboard::unknown_key) {
            return Err(CdpError::invalid_params(format!("Unknown key: \"{key}\"")));
        }
        let modifiers = modifiers_of(&self.modifiers)?;
        let settle = Settle::resolve(self.settle, default_settle);
        Ok((Step::Keyboard { press: self.press, text: self.text, modifiers, settle }, self.timeout))
    }
}

fn mouse_button(name: Option<&str>) -> CdpResult<MouseButton> {
    Ok(match name {
        None | Some("left") => MouseButton::Left,
        Some("right") => MouseButton::Right,
        Some("middle") => MouseButton::Middle,
        _ => return Err(CdpError::invalid_params("button must be left, right or middle")),
    })
}

impl MouseParams {
    fn step(self, default_settle: Settle) -> CdpResult<(Step, Option<u64>)> {
        let action = match self.action.as_str() {
            "click" => MouseAction::Click,
            "dblclick" => MouseAction::DblClick,
            "move" => MouseAction::Move,
            "down" => MouseAction::Down,
            "up" => MouseAction::Up,
            "wheel" => MouseAction::Wheel,
            _ => return Err(CdpError::invalid_params("mouse action must be click, dblclick, move, down, up or wheel")),
        };
        if matches!(action, MouseAction::Click | MouseAction::DblClick | MouseAction::Move)
            && (self.x.is_none() || self.y.is_none())
        {
            return Err(CdpError::invalid_params(format!("mouse {} needs x and y", self.action)));
        }
        if self.x.is_some() != self.y.is_some() {
            return Err(CdpError::invalid_params("mouse needs both x and y, or neither"));
        }
        let pointer = PointerOpts {
            button: mouse_button(self.button.as_deref())?,
            position: None,
            force: true,
            delta: (self.delta_x.unwrap_or(0.0), self.delta_y.unwrap_or(0.0)),
            modifiers: modifiers_of(&self.modifiers)?,
        };
        let steps = self.steps.unwrap_or(1).clamp(1, 1_000);
        let settle = Settle::resolve(self.settle, default_settle);
        Ok((Step::Mouse { action, x: self.x, y: self.y, pointer, steps, settle }, self.timeout))
    }
}

/// `{"name": "a.csv", "mimeType"?: "text/csv", "text"?: "..." | "base64"?: "..."}`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UploadParams {
    name: String,
    mime_type: Option<String>,
    text: Option<String>,
    base64: Option<String>,
}

/// Largest file `upload` reads from disk or accepts inline.
const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

fn upload_files(action: Action, value: &str, inline: Vec<UploadParams>) -> CdpResult<Vec<UploadFile>> {
    if !matches!(action, Action::Upload | Action::DropFiles) {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for f in inline {
        let bytes = match (f.text, f.base64) {
            (Some(t), None) => t.into_bytes(),
            (None, Some(b)) => crate::fetch_protocol::base64_decode(&b)?,
            (None, None) => Vec::new(),
            _ => return Err(CdpError::invalid_params("a file takes text or base64, not both")),
        };
        if bytes.len() > MAX_UPLOAD_BYTES {
            return Err(CdpError::invalid_params(format!("file {} is too large", f.name)));
        }
        let mime = f.mime_type.unwrap_or_else(|| mime_of(&f.name));
        files.push(UploadFile { name: f.name, mime, bytes, last_modified: None });
    }
    for path in value.lines().map(str::trim).filter(|l| !l.is_empty()) {
        files.push(read_upload_path(path)?);
    }
    if files.is_empty() {
        return Err(CdpError::invalid_params("upload needs files or a path in value"));
    }
    Ok(files)
}

/// MIME type by extension, without charset (a `File.type` has none).
fn mime_of(name: &str) -> String {
    let full = pyro_net::static_files::content_type(std::path::Path::new(name));
    match full {
        "application/octet-stream" => String::new(),
        full => full.split(';').next().unwrap_or(full).trim().to_owned(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectParams {
    locator: Locator,
    assert: String,
    #[serde(default)]
    expected: Value,
    #[serde(default)]
    not: bool,
    /// `css` / `attribute`: the property or attribute name (`background-color`).
    property: Option<String>,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    use_inner_text: bool,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QueryParams {
    locator: Locator,
    read: String,
    /// Key of the value in the run's `reads`.
    #[serde(rename = "as")]
    key: Option<String>,
    /// `css` / `attribute`: the property or attribute name.
    property: Option<String>,
    /// Read from every matching element into an array (no waiting).
    #[serde(default)]
    all: bool,
    /// `aria`: `"ai"` for Playwright's AI snapshot, `"agent"` for direct
    /// `agent-browser` snapshot formatting (`"default"` otherwise).
    mode: Option<String>,
    /// `aria` in AI mode: each frame's Playwright `seq` by frame id; refs
    /// in a frame with seq `n > 0` are named `f{n}e…`.
    frame_seqs: Option<std::collections::HashMap<String, u32>>,
    /// `aria` in agent mode: formatting options.
    #[serde(default)]
    agent: Option<super::aria_snapshot::AgentSnapshotOptions>,
    timeout: Option<u64>,
}

/// One `Pyro.run` step: `{"goto": {...}}`, `{"act": {...}}`, `{"check": {...}}`
/// `{"read": {...}}`, `{"route": {...}}`, `{"eval": {...}}` or
/// `{"request": {...}}`.
#[allow(clippy::large_enum_variant)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum StepParams {
    Goto(GotoParams),
    Loaded(LoadedParams),
    Idle(LoadedParams),
    Reload(LoadedParams),
    Url(UrlParams),
    Mock(MockParams),
    Unmock(UnmockParams),
    Release(ReleaseParams),
    Held(HeldParams),
    AdvanceTime(AdvanceTimeParams),
    Download(DownloadParams),
    DownloadCount(PopupParams),
    Popup(PopupParams),
    Route(RouteParams),
    Act(ActParams),
    Mouse(MouseParams),
    Keyboard(KeyboardParams),
    Check(ExpectParams),
    Read(QueryParams),
    Eval(EvalParams),
    Request(RequestParams),
    Viewport(ViewportParams),
    Media(MediaParams),
    Page(PageParams),
    MatchScreenshot(MatchScreenshotParams),
}

/// `{"matchScreenshot": {"name": "home", "baseline": "<base64 PNG>"}}`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MatchScreenshotParams {
    name: String,
    baseline: Option<String>,
    /// Hex display-list hash returned with the baseline's render.
    scene_hash: Option<String>,
    threshold: Option<f64>,
    max_diff_pixels: Option<u64>,
    max_diff_pixel_ratio: Option<f64>,
    clip: Option<ClipRect>,
    #[serde(default)]
    full_page: bool,
    locator: Option<Locator>,
    #[serde(default)]
    update: bool,
    #[serde(default)]
    capture_only: bool,
    #[serde(rename = "as")]
    key: Option<String>,
    timeout: Option<u64>,
    /// Playwright's screenshot assertion option: `disabled` (the default)
    /// renders finite animations finished and cancels infinite ones and
    /// transitions; `allow` renders them where they are.
    animations: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClipRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl MatchScreenshotParams {
    fn step(self) -> CdpResult<(Step, Option<u64>)> {
        if self.name.is_empty() {
            return Err(CdpError::invalid_params("matchScreenshot needs a name"));
        }
        let given = [self.clip.is_some(), self.full_page, self.locator.is_some()];
        if given.iter().filter(|g| **g).count() > 1 {
            return Err(CdpError::invalid_params("matchScreenshot takes one of clip, fullPage and locator"));
        }
        if let Some(l) = &self.locator {
            l.validate()?;
        }
        let threshold = self.threshold.unwrap_or(0.0);
        if !(0.0..=1.0).contains(&threshold) {
            return Err(CdpError::invalid_params("threshold must be between 0 and 1"));
        }
        let ratio = self.max_diff_pixel_ratio;
        if ratio.is_some_and(|r| !(0.0..=1.0).contains(&r)) {
            return Err(CdpError::invalid_params("maxDiffPixelRatio must be between 0 and 1"));
        }
        if let Some(c) = &self.clip {
            if !(c.width > 0.0 && c.height > 0.0) {
                return Err(CdpError::invalid_params("clip width and height must be positive"));
            }
        }
        let baseline = self.baseline.as_deref().map(crate::fetch_protocol::base64_decode).transpose()?;
        let scene_hash = match self.scene_hash.as_deref() {
            None => None,
            Some(h) => Some(u64::from_str_radix(h, 16).map_err(|_| CdpError::invalid_params("sceneHash must be hex"))?),
        };
        let settle_animations = match self.animations.as_deref() {
            None | Some("disabled") => true,
            Some("allow") => false,
            Some(other) => {
                return Err(CdpError::invalid_params(format!(
                    "matchScreenshot animations must be 'disabled' or 'allow', not '{other}'"
                )))
            }
        };
        let shot = ShotStep {
            settle_animations,
            name: self.name,
            baseline,
            scene_hash,
            threshold,
            max_diff_pixels: self.max_diff_pixels,
            max_diff_pixel_ratio: ratio,
            clip: self.clip.map(|c| (c.x, c.y, c.width, c.height)),
            full_page: self.full_page,
            locator: self.locator,
            update: self.update,
            capture_only: self.capture_only,
            key: self.key,
        };
        Ok((Step::MatchScreenshot(Box::new(shot)), self.timeout))
    }
}

/// `{"page": {"target": "popup"}}`: the `as` key of an earlier `popup`
/// step, a target id, or `main`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageParams {
    target: String,
}

/// `{"viewport": {"width": 390, "height": 844}}`: CSS px.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ViewportParams {
    width: u32,
    height: u32,
    settle: Option<bool>,
}

/// `{"media": {"colorScheme": "dark"}}`: `colorScheme` (`dark`, `light`,
/// `no-preference`), `reducedMotion` (`reduce`, `no-preference`), `media`
/// (`screen`, `print`). Replaces the page's media emulation: an omitted
/// field resets to the default (light, no-preference, screen).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MediaParams {
    color_scheme: Option<String>,
    reduced_motion: Option<String>,
    media: Option<String>,
    settle: Option<bool>,
}

impl MediaParams {
    fn step(self, default_settle: Settle) -> CdpResult<(Step, Option<u64>)> {
        let mut m = super::metrics::MediaEmulation::default();
        match self.color_scheme.as_deref() {
            None | Some("light" | "no-preference") => {}
            Some("dark") => m.color_scheme = pyro_dom::media::ColorScheme::Dark,
            Some(other) => return Err(CdpError::invalid_params(format!("media: unknown colorScheme '{other}'"))),
        }
        match self.reduced_motion.as_deref() {
            None | Some("no-preference") => {}
            Some("reduce") => m.reduced_motion = true,
            Some(other) => return Err(CdpError::invalid_params(format!("media: unknown reducedMotion '{other}'"))),
        }
        match self.media.as_deref() {
            None | Some("screen") => {}
            Some("print") => m.print = true,
            Some(other) => return Err(CdpError::invalid_params(format!("media: unknown media '{other}'"))),
        }
        let settle = Settle::resolve(self.settle, default_settle);
        Ok((Step::Media { emulation: m, settle }, None))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UrlParams {
    url: Pattern,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UnmockParams {
    url: Option<Pattern>,
}

/// `{"release": {"hold": "name"}}`: lets the requests or responses a mock
/// holds under `hold` go on; waits until one is held.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReleaseParams {
    hold: String,
    body: Option<String>,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HeldParams {
    hold: String,
    #[serde(rename = "as")]
    key: Option<String>,
    count: usize,
    status: StatusSet,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceTimeParams {
    ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DownloadParams {
    /// Directory to save the file in, under its suggested name.
    save_to: Option<String>,
    #[serde(rename = "as")]
    key: Option<String>,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PopupParams {
    #[serde(rename = "as")]
    key: Option<String>,
    timeout: Option<u64>,
}

/// `{"mock": {"url": "/api/items", "json": [...]}}`: `body` (text) or
/// `json` (serialized), `status` (200), `contentType`, `headers`, `method`,
/// `delay` (ms before the response), `abort` (a `Network.ErrorReason` such
/// as `Failed` or `ConnectionRefused`; no response), `times` (uses).
/// `passthrough: true` sends the request to the real backend and applies
/// `patch` (status, headers, json merge patch or body; implies
/// passthrough), `delay` and `hold` to its response; `hold: "name"` parks
/// the request (or, with passthrough, its response) until
/// `{"release": {"hold": "name"}}` or `delay` elapses.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MockParams {
    url: Pattern,
    method: Option<String>,
    status: Option<u16>,
    body: Option<String>,
    json: Option<Value>,
    content_type: Option<String>,
    #[serde(default)]
    headers: serde_json::Map<String, Value>,
    delay: Option<u64>,
    abort: Option<String>,
    times: Option<u32>,
    passthrough: Option<bool>,
    hold: Option<String>,
    patch: Option<PatchSpec>,
}

impl MockParams {
    fn step(self) -> CdpResult<(Step, Option<u64>)> {
        if self.body.is_some() && self.json.is_some() {
            return Err(CdpError::invalid_params("mock takes body or json, not both"));
        }
        if self.abort.is_some() && (self.body.is_some() || self.json.is_some() || self.status.is_some()) {
            return Err(CdpError::invalid_params("an aborted mock has no response"));
        }
        if self.times == Some(0) {
            return Err(CdpError::invalid_params("times must be at least 1"));
        }
        let responds = self.body.is_some() || self.json.is_some() || self.status.is_some();
        // `patch` rewrites the real response, so it implies `passthrough`.
        if self.patch.is_some() && self.passthrough == Some(false) {
            return Err(CdpError::invalid_params(
                "patch rewrites the real response: it cannot take passthrough: false",
            ));
        }
        let passthrough = self.passthrough.unwrap_or(false) || self.patch.is_some();
        if passthrough && (responds || self.abort.is_some() || self.content_type.is_some() || !self.headers.is_empty())
        {
            return Err(CdpError::invalid_params("a passthrough mock takes patch, delay and hold, not a response"));
        }
        if let Some(patch) = &self.patch {
            if patch.body.is_some() && patch.json.is_some() {
                return Err(CdpError::invalid_params("patch takes body or json, not both"));
            }
        }
        if self.hold.as_deref().is_some_and(str::is_empty) {
            return Err(CdpError::invalid_params("hold must be a name"));
        }
        let (body, default_type) = match (self.body, &self.json) {
            (Some(b), _) => (b, "text/plain; charset=utf-8"),
            (None, Some(j)) => (serde_json::to_string(j).unwrap_or_default(), "application/json"),
            (None, None) => (String::new(), "text/plain; charset=utf-8"),
        };
        let headers = self
            .headers
            .into_iter()
            .map(|(k, v)| match v {
                Value::String(s) => Ok((k, s)),
                other => Err(CdpError::invalid_params(format!("header {k} must be a string, got {other}"))),
            })
            .collect::<CdpResult<Vec<_>>>()?;
        let spec = MockSpec {
            url: self.url,
            method: self.method,
            status: self.status.unwrap_or(200),
            content_type: self.content_type,
            default_type,
            headers,
            body,
            delay: Duration::from_millis(self.delay.unwrap_or(0).min(MAX_DELAY_MS)),
            abort: self.abort,
            times: self.times,
            passthrough,
            hold: self.hold,
            responds,
            patch: self.patch,
        };
        Ok((Step::Mock(spec), None))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LoadedParams {
    timeout: Option<u64>,
    #[serde(default)]
    dom_ready: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RouteParams {
    url: String,
    /// Wait for the requests the route change started (default: true).
    settle: Option<bool>,
    timeout: Option<u64>,
}

/// How an `eval` step calls its function (see [`EvalParams`]).
#[derive(Clone, Debug)]
struct EvalCall {
    locator: Option<Locator>,
    all: bool,
    arg: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EvalParams {
    expression: String,
    #[serde(rename = "as")]
    key: Option<String>,
    /// The expression is a function: call it (Playwright's `evaluate(fn, arg)`).
    #[serde(default)]
    call: bool,
    /// Call it with the element this locator matches (waiting for exactly
    /// one), or with the array of all matches when `all`.
    locator: Option<Locator>,
    #[serde(default)]
    all: bool,
    /// Its last argument, as JSON.
    arg: Option<Box<serde_json::value::RawValue>>,
    /// How long to wait for a returned promise.
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestParams {
    #[serde(flatten)]
    matcher: RequestMatch,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunParams {
    /// Parsed one at a time, so a malformed step is reported by its index.
    steps: Vec<Box<serde_json::value::RawValue>>,
    /// Per-step timeout unless a step sets its own.
    timeout: Option<u64>,
    /// Default settle behavior for action steps in this run that omit `settle`.
    settle: Option<bool>,
}

fn timeout_of(step: Option<u64>, default: Option<u64>) -> Duration {
    Duration::from_millis(step.or(default).unwrap_or(DEFAULT_TIMEOUT_MS))
}

/// When a step started at `now` with `timeout` times out; a timeout past
/// what the clock can count never does (a century stands for it).
fn deadline_after(now: Instant, timeout: Duration) -> Instant {
    const CENTURY: Duration = Duration::from_secs(100 * 365 * 24 * 3600);
    now.checked_add(timeout).or_else(|| now.checked_add(CENTURY)).unwrap_or(now)
}

impl ActParams {
    fn step(self, settle_default: Settle) -> CdpResult<(Step, Option<u64>)> {
        self.locator.validate()?;
        let action = match self.action.as_str() {
            "click" => Action::Click,
            "fill" => Action::Fill,
            "focus" => Action::Focus,
            "check" => Action::Check,
            "uncheck" => Action::Uncheck,
            "press" => Action::Press,
            "hover" => Action::Hover,
            "dblclick" => Action::DblClick,
            "blur" => Action::Blur,
            "type" => Action::Type,
            "upload" => Action::Upload,
            "dropFiles" => Action::DropFiles,
            "drag" => Action::Drag,
            "wheel" => Action::Wheel,
            _ => {
                return Err(CdpError::invalid_params(
                    "action must be click, fill, focus, check, uncheck, press, hover, dblclick, blur, type, upload, dropFiles, drag or wheel",
                ));
            }
        };
        if action == Action::Press {
            // At once, as Playwright: a key name no retry can make known.
            if let Some(key) = super::keyboard::unknown_key(&self.value) {
                return Err(CdpError::invalid_params(format!("Unknown key: \"{key}\"")));
            }
        }
        if action == Action::Drag {
            match &self.to {
                Some(to) => to.validate()?,
                None => return Err(CdpError::invalid_params("drag needs `to`")),
            }
        }
        let files = upload_files(action, &self.value, self.files)?;
        let settle = Settle::resolve(self.settle, settle_default);
        let pointer = PointerOpts {
            button: mouse_button(self.button.as_deref())?,
            position: self.position.map(|p| (p.x, p.y)),
            force: self.force,
            delta: (self.delta_x.unwrap_or(0.0), self.delta_y.unwrap_or(0.0)),
            modifiers: modifiers_of(&self.modifiers)?,
        };
        Ok((
            Step::Act { locator: self.locator, action, value: self.value, settle, to: self.to, files, pointer },
            self.timeout,
        ))
    }
}

impl ExpectParams {
    fn step(self) -> CdpResult<(Step, Option<u64>)> {
        self.locator.validate()?;
        let assert = match self.assert.as_str() {
            "visible" => Assert::Visible,
            "hidden" => Assert::Hidden,
            "text" => Assert::Text,
            "containsText" => Assert::ContainsText,
            "value" => Assert::Value,
            "count" => Assert::Count,
            "checked" => Assert::Checked,
            "css" => Assert::Css,
            "attribute" => Assert::Attribute,
            "description" => Assert::Description,
            "focused" => Assert::Focused,
            "name" => Assert::Name,
            "enabled" => Assert::Enabled,
            "class" => Assert::Class,
            "containsClass" => Assert::ContainsClass,
            "id" => Assert::Id,
            "role" => Assert::Role,
            "attached" => Assert::Attached,
            "editable" => Assert::Editable,
            "empty" => Assert::Empty,
            "inViewport" => Assert::InViewport,
            _ => {
                return Err(CdpError::invalid_params(
                    "assert must be visible, hidden, text, containsText, value, count, checked, css, attribute, description, focused, name, enabled, class, containsClass, id, role, attached, editable, empty or inViewport",
                ));
            }
        };
        if matches!(assert, Assert::Css | Assert::Attribute) && self.property.is_none() {
            return Err(CdpError::invalid_params(format!("{} needs a property", self.assert)));
        }
        Ok((
            Step::Check {
                locator: self.locator,
                assert,
                expected: self.expected,
                not: self.not,
                property: self.property,
                ignore_case: self.ignore_case,
                use_inner_text: self.use_inner_text,
            },
            self.timeout,
        ))
    }
}

impl QueryParams {
    fn read(&self) -> CdpResult<Read> {
        self.locator.validate()?;
        Ok(match self.read.as_str() {
            "count" => Read::Count,
            "text" => Read::Text,
            "textContent" => Read::TextContent,
            "innerText" => Read::InnerText,
            "innerHTML" | "innerHtml" => Read::InnerHtml,
            "attribute" => {
                if self.property.is_none() {
                    return Err(CdpError::invalid_params("attribute needs a property"));
                }
                Read::Attribute
            }
            "checked" => Read::Checked,
            "editable" => Read::Editable,
            "value" => Read::Value,
            "visible" => Read::Visible,
            "box" => Read::Box,
            "css" => {
                if self.property.is_none() {
                    return Err(CdpError::invalid_params("css needs a property"));
                }
                Read::Css
            }
            "name" => Read::Name,
            "focused" => Read::Focused,
            "enabled" => Read::Enabled,
            "aria" => Read::Aria,
            _ => {
                return Err(CdpError::invalid_params(
                    "read must be count, text, textContent, innerText, innerHTML, attribute, checked, editable, value, visible, box, css, name, focused, enabled or aria",
                ));
            }
        })
    }
}

impl StepParams {
    fn step(self, default_settle: Settle) -> CdpResult<(Step, Option<u64>)> {
        match self {
            StepParams::Goto(p) => {
                let dom_ready = match p.wait_until.as_deref() {
                    None | Some("load") => false,
                    Some("domcontentloaded") => true,
                    _ => return Err(CdpError::invalid_params("waitUntil must be load or domcontentloaded")),
                };
                Ok((Step::Goto { url: p.url, dom_ready }, p.timeout))
            }
            StepParams::Loaded(p) => Ok((Step::Loaded { dom_ready: p.dom_ready }, p.timeout)),
            StepParams::Idle(p) => Ok((Step::Idle, p.timeout)),
            StepParams::Reload(p) => Ok((Step::Reload, p.timeout)),
            StepParams::Url(p) => Ok((Step::Url(p.url), p.timeout)),
            StepParams::Mock(p) => p.step(),
            StepParams::Unmock(p) => Ok((Step::Unmock(p.url), None)),
            StepParams::Release(p) => {
                if p.body.as_ref().is_some_and(|body| body.len() > 32 * 1024 * 1024) {
                    return Err(CdpError::invalid_params("replacement response body is too large"));
                }
                Ok((Step::Release { hold: p.hold, body: p.body }, p.timeout))
            }
            StepParams::Held(p) => {
                Ok((Step::Held { hold: p.hold, key: p.key, count: p.count, status: p.status }, p.timeout))
            }
            StepParams::AdvanceTime(p) => {
                if p.ms > 86_400_000 {
                    return Err(CdpError::invalid_params("advanceTime is limited to one day per step"));
                }
                Ok((Step::AdvanceTime { ms: p.ms }, None))
            }
            StepParams::Download(p) => Ok((Step::Download { save_to: p.save_to, key: p.key }, p.timeout)),
            StepParams::DownloadCount(p) => Ok((Step::DownloadCount { key: p.key }, p.timeout)),
            StepParams::Popup(p) => Ok((Step::Popup { key: p.key }, p.timeout)),
            StepParams::Route(p) => {
                Ok((Step::Route { url: p.url, settle: Settle::resolve(p.settle, default_settle) }, p.timeout))
            }
            StepParams::Eval(p) => {
                if let Some(l) = &p.locator {
                    l.validate()?;
                }
                if p.all && p.locator.is_none() {
                    return Err(CdpError::invalid_params("eval: `all` needs a locator"));
                }
                let call = (p.call || p.locator.is_some() || p.arg.is_some())
                    .then(|| Box::new(EvalCall { locator: p.locator, all: p.all, arg: p.arg }));
                Ok((Step::Eval { expression: p.expression, key: p.key, call }, p.timeout))
            }
            StepParams::Request(p) => Ok((Step::Request(p.matcher), p.timeout)),
            StepParams::Viewport(p) => Ok((
                Step::Viewport { width: p.width, height: p.height, settle: Settle::resolve(p.settle, default_settle) },
                None,
            )),
            StepParams::Media(p) => p.step(default_settle),
            StepParams::Page(p) => Ok((Step::Page { target: p.target }, None)),
            StepParams::MatchScreenshot(p) => p.step(),
            StepParams::Act(p) => p.step(default_settle),
            StepParams::Mouse(p) => p.step(default_settle),
            StepParams::Keyboard(p) => p.step(default_settle),
            StepParams::Check(p) => p.step(),
            StepParams::Read(p) => {
                let read = p.read()?;
                let (ai, agent) = match p.mode.as_deref() {
                    None | Some("default") => (None, None),
                    Some("ai") if read == Read::Aria => (Some(Box::new(p.frame_seqs.unwrap_or_default())), None),
                    Some("agent") if read == Read::Aria => {
                        (None, Some(Box::new(p.agent.unwrap_or_default())))
                    }
                    Some(_) => {
                        return Err(CdpError::invalid_params(
                            "mode must be default, ai, or agent for an aria read",
                        ))
                    }
                };
                Ok((
                    Step::Read { locator: p.locator, read, key: p.key, property: p.property, all: p.all, ai, agent },
                    p.timeout,
                ))
            }
        }
    }
}

/// A child frame's aria ref (`f1e5`, Playwright's `/^f(\d+)e\d+$/`).
fn frame_ref(r: &str) -> bool {
    r.strip_prefix('f')
        .and_then(|r| r.split_once('e'))
        .is_some_and(|(f, e)| [f, e].iter().all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
}

/// The CSS property a `read css` / `check css` step names: the CSS spelling (`scroll-margin-bottom`) as it is, or the
/// camel-cased CSSOM attribute `getComputedStyle(el)[name]` takes (`scrollMarginBottom`, `cssFloat`,
/// `webkitTransform`). A custom property (`--fooBar`) is case-sensitive and stays as written.
fn css_property(name: &str) -> std::borrow::Cow<'_, str> {
    if name.starts_with("--") || !name.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(name)
    } else {
        std::borrow::Cow::Owned(pyro_webapi::css::camel_to_css(name))
    }
}

fn read_value(page: &PageDom, el: NodeId, read: Read, property: Option<&str>) -> Value {
    match read {
        Read::Count => Value::Null,
        Read::Css => match property {
            Some(p) => json!(page.layout().computed_style_value(&page.dom.borrow(), el, &css_property(p))),
            None => Value::Null,
        },
        Read::Name => {
            json!(accessible_name(&page.dom.borrow(), &page.layout(), page.document(), el))
        }
        Read::Focused => json!(page.dom.borrow().focused(page.document()).ok().flatten() == Some(el)),
        Read::Enabled => json!(!disabled(&page.dom.borrow(), el)),
        Read::Aria => match super::aria_snapshot::aria_tree(&page.dom.borrow(), &page.layout(), page.document(), el) {
            Ok(tree) => tree,
            Err(e) => json!({ "error": e }),
        },
        Read::Text => json!(normalize(&text_of(&page.dom.borrow(), el))),
        Read::TextContent => json!(page.dom.borrow().text_content(el).ok().flatten()),
        Read::InnerText => {
            let dom = page.dom.borrow();
            let text = dom
                .inner_text(page.layout().style(), el)
                .unwrap_or_else(|_| dom.text_content(el).ok().flatten().unwrap_or_default());
            json!(text)
        }
        Read::InnerHtml => json!(page.dom.borrow().inner_html(el).unwrap_or_default()),
        Read::Attribute => match property {
            Some(p) => json!(attr(&page.dom.borrow(), el, p)),
            None => Value::Null,
        },
        Read::Checked => checked_state(&page.dom.borrow(), el, true).map_or(Value::Null, Checked::to_json),
        Read::Editable => json!(is_editable(&page.dom.borrow(), el)),
        Read::Value => json!(page.dom.borrow().value(el).unwrap_or_default()),
        Read::Visible => json!(is_visible(page, el)),
        Read::Box => match visible_box(page, el) {
            Some(r) => json!({"x": r.x, "y": r.y, "width": r.width, "height": r.height}),
            None => Value::Null,
        },
    }
}

/// How driving a run ended for now.
enum Drive {
    Done(StepJson),
    Park(Box<Waiter>),
}

impl EngineHost {
    fn main_document(&self, page: PageKey) -> CdpResult<Rc<PageDom>> {
        let id = self.pages.get(&page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        self.thread
            .browser
            .page(id)
            .and_then(|p| p.main_frame.page_dom.clone())
            .ok_or_else(|| CdpError::server("page has no document"))
    }

    /// The document a locator searches: the page's, or the document of the
    /// `<iframe>` its `frame` names (recursively).
    fn scope_page(
        &self,
        pid: PageId,
        page: &Rc<PageDom>,
        locator: &Locator,
    ) -> CdpResult<Result<Rc<PageDom>, Attempt>> {
        // Playwright's `_jumpToAriaRefFrameIfNeeded`: `aria-ref=f1e5` is
        // looked up in the frame whose snapshot named it, wherever the
        // locator is scoped.
        if let Some(r) = locator.aria_ref.as_deref().filter(|r| frame_ref(r)) {
            let docs = self.page_documents(pid);
            if let Some((_, doc)) = docs.into_iter().find(|(_, d)| super::aria_snapshot::ref_node(d, r).is_some()) {
                return Ok(Ok(doc));
            }
        }
        let Some(frame_locator) = &locator.frame else { return Ok(Ok(page.clone())) };
        let parent = match self.scope_page(pid, page, frame_locator)? {
            Ok(p) => p,
            Err(retry) => return Ok(Err(retry)),
        };
        let Some(owner) = frame_locator.resolve_single(&parent, &self.waiters.selectors)? else {
            return Ok(Err(Attempt::Retry(format!("{} matched no frame", frame_locator.describe()))));
        };
        {
            let dom = parent.dom.borrow();
            if !matches!(local(&dom, owner), Some("iframe" | "frame")) {
                return Ok(Err(Attempt::Retry(format!("{} is not an iframe", frame_locator.describe()))));
            }
        }
        let doc = self
            .thread
            .browser
            .frame_of_owner(pid, owner)
            .and_then(|id| self.thread.browser.frame(pid, &id))
            .and_then(|f| f.page_dom);
        Ok(match doc {
            Some(doc) if !doc.is_disposed() => Ok(doc),
            _ => Err(Attempt::Retry("the frame has no document yet".into())),
        })
    }

    /// One try of a locator step; the document it searched (for retries).
    fn attempt(&mut self, pid: PageId, page: &Rc<PageDom>, step: &Step) -> CdpResult<(Attempt, Rc<PageDom>)> {
        let locator = match step {
            Step::Act { locator, .. } | Step::Check { locator, .. } | Step::Read { locator, .. } => locator,
            _ => unreachable!("not a locator step"),
        };
        let page = match self.scope_page(pid, page, locator)? {
            Ok(p) => p,
            Err(retry) => return Ok((retry, page.clone())),
        };
        if let Step::Read { read: Read::Aria, ai: Some(seqs), .. } = step {
            let attempt = self.read_aria_ai(pid, &page, locator, seqs)?;
            return Ok((attempt, page));
        }
        if let Step::Read { read: Read::Aria, agent: Some(opts), .. } = step {
            let attempt = self.read_aria_agent(&page, locator, opts)?;
            return Ok((attempt, page));
        }
        let attempt = self.attempt_in(pid, &page, step)?;
        Ok((attempt, page))
    }

    /// The live documents of a page's frames, with their frame ids.
    fn page_documents(&self, pid: PageId) -> Vec<(String, Rc<PageDom>)> {
        let browser = &self.thread.browser;
        browser
            .frames(pid)
            .into_iter()
            .filter_map(|f| browser.frame(pid, &f.id).and_then(|f| f.page_dom.map(|d| (f.id.0, d))))
            .filter(|(_, d)| !d.is_disposed())
            .collect()
    }

    /// `ariaSnapshot({ mode: "ai" })` of the locator's element: refs named
    /// after the document's frame seq; each `<iframe>` with a ref carries
    /// its frame's id (`frameId`) so the client can snapshot it next.
    fn read_aria_ai(
        &mut self,
        pid: PageId,
        page: &Rc<PageDom>,
        locator: &Locator,
        seqs: &std::collections::HashMap<String, u32>,
    ) -> CdpResult<Attempt> {
        let Some(el) = locator.resolve_single(page, &self.waiters.selectors)? else {
            return Ok(Attempt::Retry(format!("{} matched no element", locator.describe())));
        };
        let prefix = if seqs.is_empty() {
            String::new()
        } else {
            let docs = self.page_documents(pid);
            let seq = docs.iter().find(|(_, d)| Rc::ptr_eq(d, page)).and_then(|(id, _)| seqs.get(id)).copied();
            match seq {
                Some(n) if n > 0 => format!("f{n}"),
                _ => String::new(),
            }
        };
        let browser = &self.thread.browser;
        let raw = match super::aria_snapshot::aria_tree_ai_raw(page, el, &prefix, |owner| {
            browser.frame_of_owner(pid, owner).map(|id| id.0)
        }) {
            Ok(r) => r,
            Err(e) => return Ok(Attempt::Done(json!({ "error": e }))),
        };
        Ok(Attempt::DoneRaw(raw))
    }

    fn read_aria_agent(
        &mut self,
        page: &Rc<PageDom>,
        locator: &Locator,
        opts: &super::aria_snapshot::AgentSnapshotOptions,
    ) -> CdpResult<Attempt> {
        let Some(el) = locator.resolve_single(page, &self.waiters.selectors)? else {
            return Ok(Attempt::Retry(format!("{} matched no element", locator.describe())));
        };
        match super::aria_snapshot::aria_tree_agent_raw(page, el, "", opts) {
            Ok(raw) => Ok(Attempt::DoneRaw(raw)),
            Err(e) => Ok(Attempt::Done(json!({ "error": e }))),
        }
    }

    fn attempt_in(&mut self, pid: PageId, page: &Rc<PageDom>, step: &Step) -> CdpResult<Attempt> {
        let no_match = |locator: &Locator| Attempt::Retry(format!("{} matched no element", locator.describe()));
        match step {
            Step::Goto { .. }
            | Step::Loaded { .. }
            | Step::Idle
            | Step::Reload
            | Step::Url(_)
            | Step::Mock(_)
            | Step::Unmock(_)
            | Step::Release { .. }
            | Step::AdvanceTime { .. }
            | Step::Held { .. }
            | Step::Download { .. }
            | Step::DownloadCount { .. }
            | Step::Popup { .. }
            | Step::Route { .. }
            | Step::Eval { .. }
            | Step::Viewport { .. }
            | Step::Media { .. }
            | Step::Page { .. }
            | Step::Request(_)
            | Step::Mouse { .. }
            | Step::Keyboard { .. }
            | Step::MatchScreenshot(_) => {
                unreachable!("not a locator step")
            }
            Step::Act { locator, action, value, to, files, pointer, .. } => {
                let Some(el) = locator.resolve_single(page, &self.waiters.selectors)? else { return Ok(no_match(locator)) };
                let result = match action {
                    Action::Upload => upload(page, el, files),
                    Action::DropFiles => drop_files(page, el, files),
                    _ => {
                        let page_quiet = self.thread.browser.page_work(pid).is_none_or(|w| {
                            w.tasks == 0
                                && w.frames == 0
                                && w.observers == 0
                                && w.scrolls == 0
                                && w.navigations == 0
                        }) && self.thread.browser.page_timeouts_due(pid, TURN) == 0;
                        if *action == Action::Drag {
                            let to = to.as_ref().ok_or_else(|| CdpError::invalid_params("drag needs `to`"))?;
                            let Some(target) = to.resolve_single(page, &self.waiters.selectors)? else {
                                return Ok(Attempt::Retry(format!("{} matched no drop target", to.describe())));
                            };
                            if visible_box(page, el).is_none() {
                                return Ok(Attempt::Retry("element is not visible".into()));
                            }
                            drag(page, el, target, page_quiet, &mut self.waiters.quiet_handles)
                        } else {
                            act(page, el, *action, value, *pointer, page_quiet, &mut self.waiters.quiet_handles)
                        }
                    }
                };
                if matches!(result, Attempt::Done(_) | Attempt::Continue(_)) {
                    self.thread.browser.checkpoint();
                }
                Ok(result)
            }
            Step::Check { locator, assert, expected, not, property, ignore_case, use_inner_text } => {
                let found = match assert {
                    Assert::Count => locator.resolve(page, &self.waiters.selectors)?,
                    Assert::Attached => {
                        locator.resolve_at_limited(page, &self.waiters.selectors, page.document(), Some(1))?
                    }
                    _ => {
                        let limited =
                            locator.resolve_at_limited(page, &self.waiters.selectors, page.document(), Some(2))?;
                        if limited.len() >= 2 {
                            locator.resolve(page, &self.waiters.selectors)?
                        } else {
                            limited
                        }
                    }
                };
                expect(
                    page,
                    &found,
                    locator,
                    *assert,
                    expected,
                    *not,
                    property.as_deref(),
                    *ignore_case,
                    *use_inner_text,
                )
            }
            Step::Read { locator, read, property, all, .. } => {
                if *read == Read::Count {
                    let found = locator.resolve(page, &self.waiters.selectors)?;
                    return Ok(Attempt::Done(json!(found.len())));
                }
                if *all {
                    let found = locator.resolve(page, &self.waiters.selectors)?;
                    let values: Vec<Value> =
                        found.iter().map(|&el| read_value(page, el, *read, property.as_deref())).collect();
                    return Ok(Attempt::Done(json!(values)));
                }
                let Some(el) = locator.resolve_single(page, &self.waiters.selectors)? else {
                    return Ok(no_match(locator));
                };
                Ok(Attempt::Done(read_value(page, el, *read, property.as_deref())))
            }
        }
    }

    #[cfg(not(feature = "render"))]
    fn start_shot(&mut self, _pid: PageId, _spec: &ShotStep, _element: Option<NodeId>) -> CdpResult<RenderSettlement> {
        Err(CdpError::server("matchScreenshot: pyro was built without the render feature"))
    }

    /// Binds any `objectId` / `backendNodeId` locator references against the
    /// session's handle table or DOM node registry on command entry.
    fn bind_locator(&mut self, cmd: &PageCommand<'_, '_>, loc: &mut Locator) -> CdpResult<()> {
        if let Some(object_id) = &loc.object_id {
            let handles = self
                .sessions
                .get(cmd.session_id)
                .ok_or_else(|| CdpError::server("session is gone"))?
                .handles
                .clone();
            let (context, object) = {
                let table = handles.borrow();
                let (context, object) = table.get(object_id)?;
                (context, object.clone())
            };
            let realm = self.target_realm(cmd.page, Some(context))?;
            let scope = realm.scope().map_err(super::remote::js_to_cdp)?;
            let data = scope
                .unwrap::<pyro_webapi::node::Node>(object.get(&scope))
                .ok_or_else(|| CdpError::server("Object is not a DOM node"))?;
            let doc = data.page().clone();
            loc.resolved_node = Some((Rc::downgrade(&doc), data.id));
        } else if loc.backend_node_id.is_some() {
            return Err(CdpError::unsupported("backendNodeId in locator (use objectId)"));
        }
        if let Some(w) = loc.within.as_deref_mut() {
            self.bind_locator(cmd, w)?;
        }
        if let Some(o) = loc.of.as_deref_mut() {
            self.bind_locator(cmd, o)?;
        }
        if let Some(f) = loc.frame.as_deref_mut() {
            self.bind_locator(cmd, f)?;
        }
        for l in &mut loc.or {
            self.bind_locator(cmd, l)?;
        }
        for l in &mut loc.and {
            self.bind_locator(cmd, l)?;
        }
        if let Some(f) = &mut loc.filter {
            if let Some(h) = &mut f.has {
                self.bind_locator(cmd, h)?;
            }
            if let Some(h) = &mut f.has_not {
                self.bind_locator(cmd, h)?;
            }
        }
        Ok(())
    }

    fn bind_step(&mut self, cmd: &PageCommand<'_, '_>, step: &mut Step) -> CdpResult<()> {
        match step {
            Step::Act { locator, to, .. } => {
                self.bind_locator(cmd, locator)?;
                if let Some(to) = to {
                    self.bind_locator(cmd, to)?;
                }
            }
            Step::Check { locator, .. } | Step::Read { locator, .. } => self.bind_locator(cmd, locator)?,
            Step::Eval { call: Some(c), .. } => {
                if let Some(loc) = &mut c.locator {
                    self.bind_locator(cmd, loc)?;
                }
            }
            Step::MatchScreenshot(shot) => {
                if let Some(loc) = &mut shot.locator {
                    self.bind_locator(cmd, loc)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn driver_domain(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        let (mut steps, single) = match action {
            "act" => {
                let (step, timeout) = cmd.command.params::<ActParams>()?.step(Settle::None)?;
                (vec![(step, timeout_of(timeout, None))], true)
            }
            "expect" => {
                let (mut step, timeout) = cmd.command.params::<ExpectParams>()?.step()?;
                self.bind_step(cmd, &mut step)?;
                // Synchronous fast path: avoids Vec/Job/Waiter/step-clone allocations
                // when the assertion already holds on the first check (the common case).
                if let Some(pid) = self.pages.get(&cmd.page).map(|s| s.id) {
                    let page = self.main_document(cmd.page)?;
                    match self.attempt(pid, &page, &step)? {
                        (Attempt::Done(value), _) => {
                            self.collector.push(Queued::Frame(msg::result_frame(
                                cmd.command.id,
                                &value,
                                Some(cmd.session_id),
                            )));
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                (vec![(step, timeout_of(timeout, None))], true)
            }
            "idle" => {
                let p = cmd.command.params::<Option<LoadedParams>>()?.unwrap_or(LoadedParams { timeout: None, dom_ready: false });
                (vec![(Step::Idle, timeout_of(p.timeout, None))], true)
            }
            "run" => {
                let p: RunParams = cmd.command.params()?;
                if p.steps.len() > MAX_STEPS {
                    return Err(CdpError::invalid_params("too many steps"));
                }
                let default_settle = Settle::resolve(p.settle, Settle::Navigation);
                let mut steps = Vec::with_capacity(p.steps.len());
                for (i, raw) in p.steps.iter().enumerate() {
                    let (step, timeout) = serde_json::from_str::<StepParams>(raw.get())
                        .map_err(|e| CdpError::invalid_params(e.to_string()))
                        .and_then(|s| s.step(default_settle))
                        .map_err(|e| CdpError::invalid_params(format!("step {i}: {}", e.message)))?;
                    steps.push((step, timeout_of(timeout, p.timeout)));
                }
                (steps, false)
            }
            "query" => return self.driver_query(cmd),
            "cancelRun" => return Ok(Some(json!({ "cancelled": self.cancel_runs(cmd.session_id) }))),
            // `Pyro.dialogs {block}`: dialogs this page's driver steps open wait
            // for `Page.handleJavaScriptDialog` like other dialogs (dialog.rs)
            // instead of returning what a dismissed one gives.
            "dialogs" => {
                #[derive(Deserialize)]
                struct P {
                    block: bool,
                }
                let p = cmd.command.params::<P>()?;
                let id = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
                self.collector.dialogs.set_driver_blocking(id, p.block);
                return Ok(Some(json!({})));
            }
            _ => return Err(CdpError::unsupported(&cmd.command.method)),
        };
        for (step, _) in &mut steps {
            self.bind_step(cmd, step)?;
        }
        if !single {
            // Requests the net thread announced before the run are not its own.
            self.flush_network();
        }
        let state = self.pages.get_mut(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?;
        let pid = state.id;
        let downloads_from = state.downloads.len();
        // A run records the page's requests from here on (`request` steps, reply).
        let log_from = if single {
            None
        } else if let Some(log) = &state.network.log {
            Some(log.seq())
        } else {
            state.network.log = Some(Default::default());
            self.update_network_subscriptions();
            Some(0)
        };
        if steps.iter().any(|(s, _)| matches!(s, Step::Request(m) if m.response_body)) {
            if let Some(log) = self.pages.get_mut(&cmd.page).and_then(|s| s.network.log.as_mut()) {
                log.capture_bodies = true;
            }
        }
        let popups_from = self.popups.len();
        let now = Instant::now();
        let first = steps.first().map_or(Duration::ZERO, |(_, t)| *t);
        let job = Job {
            id: cmd.command.id,
            session: cmd.session_id.to_owned(),
            page: cmd.page,
            pid,
            steps: steps.into_iter().map(|(s, t)| (Rc::new(s), t)).collect(),
            index: 0,
            results: Vec::new(),
            reads: Default::default(),
            single,
            started: now,
            // Read once for this Pyro.run; never on a DOM read or retry.
            trace: (!single && std::env::var("PYRO_RUN_STEP_TRACE").is_ok_and(|value| value == "1")).then(|| {
                RunStepTrace {
                    process_id: std::process::id(),
                    active: Cell::new(None),
                    attempts_started: Cell::new(0),
                    attempts_completed: Cell::new(0),
                    attempt_ms: Cell::new(0.0),
                    post_eval_turn: Cell::new(None),
                    waits: WaitTrace::default(),
                }
            }),
            log_from,
            downloads_from,
            popups_from,
            home: cmd.page,
            parked: Vec::new(),
        };
        let waiter = Waiter {
            job,
            phase: Phase::Try,
            step_deadline: deadline_after(now, first),
            doc: Weak::new(),
            seen: 0,
            reason: String::new(),
            poll_at: None,
        };
        match self.drive(waiter)? {
            Drive::Done(value) => {
                self.collector.push(Queued::Frame(msg::result_frame(
                    cmd.command.id,
                    &value,
                    Some(cmd.session_id),
                )));
                Ok(None)
            }
            Drive::Park(w) => {
                if self.waiters.list.len() >= MAX_WAITERS {
                    return Err(CdpError::server("too many waiting Pyro commands"));
                }
                w.trace_wait(&self.thread.browser, Instant::now());
                self.waiters.list.push(*w);
                self.publish_deadlines();
                // Replied by `service_waiters`.
                Ok(None)
            }
        }
    }

    /// Runs a job's steps until one has to wait or the last one is done.
    fn drive(&mut self, mut w: Waiter) -> CdpResult<Drive> {
        loop {
            if self.running.stopped_now() {
                // A `Pyro.cancelRun` stopped a script this run ran (an event
                // handler of its action that never returned): it ends here.
                return Err(w.cancelled(&self.thread.browser, true));
            }
            w.job.trace_step_start();
            let now = Instant::now();
            let pid = w.job.pid;
            match std::mem::replace(&mut w.phase, Phase::Try) {
                Phase::Settle { after, since, until, mut updates, .. } => {
                    let mut work = self.thread.browser.page_work_since(pid, after);
                    if updates > 0 && now < until && work.is_some_and(|w| w.only_rendering()) {
                        // Only the frame interval holds the page: its
                        // rendering update runs now. The scroll events it
                        // fires and the sizes it finds changed are run by
                        // tasks, which the settle then waits for.
                        updates -= 1;
                        self.thread.browser.update_rendering(pid);
                        work = self.thread.browser.page_work_since(pid, after);
                    }
                    let quiet = work.is_none_or(|w| w.quiet());
                    let navigating = work.is_some_and(|w| w.navigations > 0);
                    let requests = work.is_some_and(|w| w.requests > 0);
                    let limit = if navigating {
                        w.step_deadline
                    } else if requests {
                        w.step_deadline.min(since + SETTLE_REQUEST_MAX)
                    } else {
                        until
                    };
                    if !quiet && now < limit {
                        w.phase = Phase::Settle { after, since, until, updates, navigating, requests };
                        return Ok(Drive::Park(Box::new(w)));
                    }
                    w.job.trace_settle(since.elapsed().as_secs_f64() * 1e3, work.as_ref().filter(|_| !quiet));
                    if let Some(StepJson::Value(Value::Object(r))) = w.job.results.last_mut() {
                        r.insert("settleMs".into(), json!(since.elapsed().as_secs_f64() * 1e3));
                        if let (false, Some(work)) = (quiet, work) {
                            r.insert("settled".into(), json!(false));
                            r.insert("pending".into(), pending_json(&work));
                        }
                    }
                    self.next_step(&mut w);
                }
                Phase::Navigate => {
                    let navigating = self.thread.browser.page_work(pid).is_some_and(|w| w.navigations > 0);
                    if navigating && now < w.step_deadline {
                        w.phase = Phase::Navigate;
                        return Ok(Drive::Park(Box::new(w)));
                    }
                    self.next_step(&mut w);
                }
                Phase::Deliver { requests, until } => {
                    if now < until && undelivered(&self.thread.browser, pid, &requests) {
                        // Woken by the replies' completion tasks. A request
                        // stops counting as in flight a moment after its
                        // last one is posted, so look again shortly in case
                        // that task ran first and nothing else wakes the loop.
                        w.poll_at = Some(now + URL_POLL);
                        w.phase = Phase::Deliver { requests, until };
                        return Ok(Drive::Park(Box::new(w)));
                    }
                    // The turn in which the page handles the replies.
                    w.poll_at = None;
                    w.phase = Phase::Act { seq: None, before: None, hop: None, at: self.turn_end(pid), check_nav: false };
                }
                Phase::Await(settled) => {
                    let outcome = settled.borrow_mut().take();
                    match outcome {
                        Some(Ok(value)) => {
                            let step = w.job.steps[w.job.index].0.clone();
                            self.finish_step(&mut w, &step, value, None, true);
                        }
                        Some(Err(message)) => {
                            return Err(w.job.fail(CdpError::server(format!("rejected: {message}"))));
                        }
                        None => {
                            if now >= w.step_deadline {
                                let error = CdpError::server(format!(
                                    "timed out after {} ms waiting for the promise to settle",
                                    w.job.steps[w.job.index].1.as_millis()
                                ));
                                return Err(w.job.fail(error));
                            }
                            w.phase = Phase::Await(settled);
                            return Ok(Drive::Park(Box::new(w)));
                        }
                    }
                }
                Phase::Render(settled) => {
                    let outcome = settled.borrow_mut().take();
                    match outcome {
                        Some(Ok(value)) => {
                            let step = w.job.steps[w.job.index].0.clone();
                            self.finish_step(&mut w, &step, StepJson::Value(value), None, true);
                        }
                        Some(Err(error)) => return Err(w.job.fail(error)),
                        None => {
                            if now >= w.step_deadline {
                                let error = CdpError::server(format!(
                                    "timed out after {} ms waiting for the screenshot",
                                    w.job.steps[w.job.index].1.as_millis()
                                ));
                                return Err(w.job.fail(error));
                            }
                            w.phase = Phase::Render(settled);
                            return Ok(Drive::Park(Box::new(w)));
                        }
                    }
                }
                Phase::Act { seq, before, mut hop, at, check_nav } => {
                    if now < at {
                        w.phase = Phase::Act { seq, before, hop, at, check_nav };
                        return Ok(Drive::Park(Box::new(w)));
                    }
                    let done = hop.get_or_insert_with(|| self.marker());
                    // A starved loop cannot hold the step past its deadline.
                    if !done.get() && now < w.step_deadline {
                        w.phase = Phase::Act { seq, before, hop, at, check_nav };
                        return Ok(Drive::Park(Box::new(w)));
                    }
                    let Some(mut seq) = seq else {
                        // The turn after a step.
                        w.job.trace_post_eval_turn_finish("end");
                        if check_nav
                            && self.thread.browser.page_work(pid).is_some_and(|work| work.navigations > 0)
                        {
                            w.phase = Phase::Navigate;
                            continue;
                        }
                        self.next_step(&mut w);
                        continue;
                    };
                    let hop_done = done.get();
                    let advanced = if now >= w.step_deadline {
                        let reason = "input action did not become ready before its deadline";
                        let work = self.thread.browser.page_work(pid).map_or_else(
                            || "page=gone".to_owned(),
                            |w| {
                                format!(
                                    "tasks={}, timers={}, frames={}, observers={}, scrolls={}, requests={}",
                                    w.tasks, w.timers, w.frames, w.observers, w.scrolls, w.requests
                                )
                            },
                        );
                        Err(format!("{reason} (hop_done={hop_done}, {work}, {})", seq.wait_diagnostics()))
                    } else {
                        let page_quiet = self.thread.browser.page_work(pid).is_none_or(|w| {
                            w.tasks == 0
                                && w.frames == 0
                                && w.observers == 0
                                && w.scrolls == 0
                                && w.navigations == 0
                        }) && self.thread.browser.page_timeouts_due(pid, TURN) == 0;
                        seq.advance(page_quiet, &mut self.waiters.quiet_handles)
                    };
                    self.thread.browser.checkpoint();
                    match advanced {
                        Ok(None) => {
                            // Waiting for the stability check's frame: that frame is
                            // the turn (its page callbacks run in it too), so wake when
                            // it has run instead of after `TURN`, which the pending
                            // frame itself would otherwise add.
                            let (hop, at) = match seq.stability_frame() {
                                Some(frame) => (Some(frame), now),
                                None => (None, self.turn_end(pid)),
                            };
                            w.phase = Phase::Act { seq: Some(seq), before, hop, at, check_nav };
                            return Ok(Drive::Park(Box::new(w)));
                        }
                        Ok(Some(value)) => {
                            let step = w.job.steps[w.job.index].0.clone();
                            self.finish_step(&mut w, &step, StepJson::Value(value), before, true);
                        }
                        Err(reason) => {
                            let (step, timeout) = w.job.steps[w.job.index].clone();
                            return self.park_retry(w, &step, timeout, Some(&seq.page), reason, now);
                        }
                    }
                }
                Phase::Load { loader, dom_ready, navigation } => {
                    match load_state(&self.thread.browser, pid, &loader, dom_ready, navigation) {
                        LoadState::Reached => {}
                        LoadState::Follow(next) => {
                            w.phase = Phase::Load { loader: next, dom_ready, navigation };
                            continue;
                        }
                        LoadState::Failed => {
                            let error = CdpError::server("the navigation failed before its document loaded");
                            return Err(w.job.fail(error));
                        }
                        LoadState::Waiting => {
                            if now >= w.step_deadline {
                                let error = CdpError::server(format!(
                                    "timed out after {} ms waiting for {}",
                                    w.job.steps[w.job.index].1.as_millis(),
                                    if dom_ready { "DOMContentLoaded" } else { "load" }
                                ));
                                return Err(w.job.fail(error));
                            }
                            w.phase = Phase::Load { loader, dom_ready, navigation };
                            return Ok(Drive::Park(Box::new(w)));
                        }
                    }
                    if self.thread.browser.page(pid).is_none() {
                        return Err(w.job.fail(CdpError::server("page is gone")));
                    }
                    w.job.results.push(StepJson::Value(json!({})));
                    self.next_step(&mut w);
                }
                Phase::Try => {
                    let Some((step, timeout)) = w.job.steps.get(w.job.index) else {
                        // The loop serves the waiters before it reads what the
                        // net thread announced: a request sent in the turn that
                        // ended the run (a `held` step may have read its parked
                        // response already) is one of the run's. The collector
                        // also holds response observations released when the
                        // page's fetch read them: drained here, ahead of the
                        // reply queued behind them anyway, the log has how the
                        // requests the page has seen finish ended.
                        self.drain_collector();
                        self.flush_network();
                        let requests = self.logged_requests(&w.job);
                        return Ok(Drive::Done(w.job.reply(requests)));
                    };
                    let (step_rc, timeout) = (Rc::clone(step), *timeout);
                    let step: &Step = &step_rc;
                    if let Step::Goto { url, dom_ready } = step {
                        let loader = self
                            .thread
                            .browser
                            .navigate(pid, NavigateOpts::address_bar(url.as_str()))
                            .map_err(|e| w.job.fail(CdpError::server(format!("navigation failed: {e}"))))?;
                        self.thread.browser.checkpoint();
                        w.phase = Phase::Load { loader: loader.0, dom_ready: *dom_ready, navigation: true };
                        continue;
                    }
                    if let Step::Loaded { dom_ready } = step {
                        let loader = loader_to_wait_for(&self.thread.browser, pid);
                        w.phase = Phase::Load { loader, dom_ready: *dom_ready, navigation: false };
                        continue;
                    }
                    if let Step::Idle = step {
                        w.job.results.push(StepJson::Value(json!({})));
                        w.phase = Phase::Settle {
                            after: 0,
                            since: now,
                            until: w.step_deadline,
                            updates: SETTLE_UPDATES,
                            navigating: false,
                            requests: false,
                        };
                        continue;
                    }
                    if let Step::Reload = step {
                        let url = self
                            .thread
                            .browser
                            .page(pid)
                            .map(|p| p.main_frame.url.clone())
                            .ok_or_else(|| w.job.fail(CdpError::server("page is gone")))?;
                        let loader = self
                            .thread
                            .browser
                            .navigate_with_handling(
                                pid,
                                NavigateOpts::address_bar(url.as_str()),
                                pyro_browser::HistoryHandling::Reload,
                            )
                            .map_err(|e| w.job.fail(CdpError::server(format!("reload failed: {e}"))))?;
                        self.thread.browser.checkpoint();
                        w.phase = Phase::Load { loader: loader.0, dom_ready: false, navigation: true };
                        continue;
                    }
                    let before = matches!(
                        step,
                        Step::Act { settle: Settle::Full, .. }
                            | Step::Mouse { settle: Settle::Full, .. }
                            | Step::Keyboard { settle: Settle::Full, .. }
                            | Step::Route { settle: Settle::Full, .. }
                            | Step::Viewport { settle: Settle::Full, .. }
                            | Step::Media { settle: Settle::Full, .. }
                    )
                    .then(|| self.thread.browser.request_mark(pid));
                    // Whether a step that does not settle gets its turn: not an
                    // `eval` whose script left the page nothing to run.
                    let mut turn = true;
                    let (attempt, page) = match &step {
                        Step::Request(m) => {
                            let span = w.job.trace_attempt("request_attempt");
                            let attempt = self.match_request(&w.job, m);
                            if let Some(span) = span {
                                span.finish(Some(&attempt));
                            }
                            (attempt, None)
                        }
                        Step::Url(pattern) => {
                            let url =
                                self.thread.browser.page(pid).map(|p| p.main_frame.url.clone()).unwrap_or_default();
                            let attempt = if pattern.matches(&url, false) {
                                Attempt::Done(json!({ "url": url }))
                            } else {
                                Attempt::Retry(format!("url is {url}"))
                            };
                            (attempt, None)
                        }
                        Step::Download { save_to, .. } => (self.next_download(&mut w.job, save_to.as_deref()), None),
                        Step::DownloadCount { .. } => {
                            let state = self.pages.get(&w.job.page).ok_or_else(|| CdpError::server("page is gone"))?;
                            (Attempt::Done(json!(state.download_count)), None)
                        }
                        Step::Popup { .. } => (self.next_popup(&mut w.job), None),
                        Step::Viewport { width, height, .. } => {
                            self.resize_viewport(w.job.page, *width, *height).map_err(|e| w.job.fail(e))?;
                            (Attempt::Done(json!({ "width": width, "height": height })), None)
                        }
                        Step::Media { emulation, .. } => {
                            self.apply_media_emulation(w.job.page, *emulation).map_err(|e| w.job.fail(e))?;
                            (Attempt::Done(json!({})), None)
                        }
                        Step::Page { target } => (self.switch_page(&mut w.job, target), None),
                        Step::Mock(spec) => (self.register_mock(w.job.page, spec).map_err(|e| w.job.fail(e))?, None),
                        Step::Unmock(pattern) => {
                            let removed = self.remove_mocks(w.job.page, pattern.as_ref()).map_err(|e| w.job.fail(e))?;
                            (Attempt::Done(json!({ "removed": removed })), None)
                        }
                        Step::Release { hold, body } => {
                            match self.release_hold(w.job.page, hold, body.as_deref()).map_err(|e| w.job.fail(e))? {
                                Some((released, delivered)) => {
                                    w.job.results.push(StepJson::Value(json!({ "released": released })));
                                    if delivered.is_empty() {
                                        // Sent on to the network: nothing reaches the page yet.
                                        self.next_step(&mut w);
                                    } else {
                                        w.phase = Phase::Deliver { requests: delivered, until: now + SETTLE_MAX };
                                    }
                                    continue;
                                }
                                None => (Attempt::Retry(format!("nothing is held under {hold:?} yet")), None),
                            }
                        }
                        Step::Held { hold, count, status, .. } => {
                            let context =
                                self.pages.get(&w.job.page).ok_or_else(|| CdpError::server("page is gone"))?.context;
                            let mocks =
                                &self.contexts.get(&context).ok_or_else(|| CdpError::server("context is gone"))?.mocks;
                            let responses = mocks.held_responses(hold);
                            let statuses: Vec<u16> = responses
                                .iter()
                                .filter_map(|response| response["status"].as_u64().map(|status| status as u16))
                                .collect();
                            let attempt = if statuses.len() == *count
                                && statuses.iter().all(|s| status.accepts(Some(*s)))
                            {
                                Attempt::Done(json!({ "count": count, "statuses": statuses, "responses": responses }))
                            } else {
                                Attempt::Retry(format!(
                                    "held response statuses {statuses:?}, want {count} matching {status:?}"
                                ))
                            };
                            (attempt, None)
                        }
                        Step::AdvanceTime { ms } => {
                            self.thread
                                .browser
                                .advance_time_explicit(Duration::from_millis(*ms))
                                .map_err(|e| w.job.fail(CdpError::server(format!("clock advance failed: {e}"))))?;
                            self.thread.browser.checkpoint();
                            (Attempt::Done(json!({ "advanced": ms })), None)
                        }
                        Step::Eval { expression, call: Some(call), .. } => {
                            let main = self.main_document(w.job.page).map_err(|e| w.job.fail(e))?;
                            let (doc, nodes) = match &call.locator {
                                None => (main, Vec::new()),
                                Some(locator) => {
                                    let doc = match self.scope_page(pid, &main, locator).map_err(|e| w.job.fail(e))? {
                                        Ok(doc) => doc,
                                        Err(Attempt::Retry(reason) | Attempt::RetrySoon(reason)) => {
                                            return self.park_retry(w, &step, timeout, Some(&main), reason, now);
                                        }
                                        Err(_) => unreachable!("scope_page only retries"),
                                    };
                                    let found =
                                        locator.resolve(&doc, &self.waiters.selectors).map_err(|e| w.job.fail(e))?;
                                    let nodes = if call.all {
                                        found
                                    } else {
                                        match single(&found, &doc.dom.borrow(), locator) {
                                            Ok(Some(id)) => vec![id],
                                            Ok(None) => {
                                                let reason = format!("{} matched no element", locator.describe());
                                                return self.park_retry(w, &step, timeout, Some(&doc), reason, now);
                                            }
                                            Err(e) => return Err(w.job.fail(e)),
                                        }
                                    };
                                    (doc, nodes)
                                }
                            };
                            let stamp = self.thread.browser.work_stamp(pid);
                            match self
                                .call_step(w.job.page, &doc, expression, call, &nodes)
                                .map_err(|e| w.job.fail(e))?
                            {
                                Evaluated::Value(value) => {
                                    turn = stamp.is_none() || self.thread.browser.work_stamp(pid) != stamp;
                                    (Attempt::DoneRaw(match value {
                                        StepJson::Raw(r) => r,
                                        StepJson::Value(v) => serde_json::value::RawValue::from_string(v.to_string())
                                            .expect("Value serializes to JSON"),
                                        StepJson::Reply(_) => unreachable!("eval_step never returns Reply"),
                                    }), None)
                                }
                                Evaluated::Pending(settled) => {
                                    w.phase = Phase::Await(settled);
                                    continue;
                                }
                            }
                        }
                        Step::Eval { expression, .. } => {
                            let stamp = self.thread.browser.work_stamp(pid);
                            match self
                                .eval_step(pid, expression, w.job.trace_stage_context())
                                .map_err(|e| w.job.fail(e))?
                            {
                                Evaluated::Value(value) => {
                                    turn = stamp.is_none() || self.thread.browser.work_stamp(pid) != stamp;
                                    (Attempt::DoneRaw(match value {
                                        StepJson::Raw(r) => r,
                                        StepJson::Value(v) => serde_json::value::RawValue::from_string(v.to_string())
                                            .expect("Value serializes to JSON"),
                                        StepJson::Reply(_) => unreachable!("eval_step never returns Reply"),
                                    }), None)
                                }
                                Evaluated::Pending(settled) => {
                                    w.phase = Phase::Await(settled);
                                    continue;
                                }
                            }
                        }
                        Step::MatchScreenshot(shot) => {
                            let clip = match &shot.locator {
                                None => None,
                                Some(locator) => {
                                    let page = self.main_document(w.job.page).map_err(|e| w.job.fail(e))?;
                                    match locator.resolve_single(&page, &self.waiters.selectors) {
                                        Ok(Some(id)) => Some(id),
                                        Ok(None) => {
                                            let reason = format!("{} matches no element", locator.describe());
                                            return self.park_retry(w, &step, timeout, Some(&page), reason, now);
                                        }
                                        Err(e) => return Err(w.job.fail(e)),
                                    }
                                }
                            };
                            let settled = self.start_shot(pid, shot, clip).map_err(|e| w.job.fail(e))?;
                            w.phase = Phase::Render(settled);
                            continue;
                        }
                        Step::Route { url, .. } => {
                            // `pushState` on `about:blank` throws (origin null): a
                            // prepared page whose navigation is under way gets
                            // there; one that never navigated never will.
                            // Nor on the error document of a failed navigation (one
                            // under way may still get there).
                            let failed = self.thread.browser.page(pid).and_then(|p| {
                                p.main_frame.unreachable.clone().filter(|_| p.pending_loader().is_none())
                            });
                            if let Some(failed) = failed {
                                return Err(w.job.fail(CdpError::server(format!(
                                    "the page shows the error document of its navigation to {} ({}): \
                                     route needs a document",
                                    failed.url, failed.error
                                ))));
                            }
                            let blank =
                                self.thread.browser.page(pid).filter(|p| {
                                    p.main_frame.url == "about:blank" || p.main_frame.unreachable.is_some()
                                });
                            if let Some(p) = blank {
                                if p.pending_loader().is_none() {
                                    return Err(w.job.fail(CdpError::server(
                                        "the page is on about:blank: route needs a document \
                                         (goto a URL first, or loaded on a prepared page)",
                                    )));
                                }
                                (
                                    Attempt::Retry("the page is still on about:blank, its navigation pending".into()),
                                    None,
                                )
                            } else {
                                let url = serde_json::to_string(url).unwrap_or_default();
                                let src = format!(
                                    "history.pushState(null, '', {url}); \
                                     dispatchEvent(new PopStateEvent('popstate', {{ state: history.state }})); null"
                                );
                                self.eval_step(pid, &src, None).map_err(|e| w.job.fail(e))?;
                                (Attempt::Done(json!({})), None)
                            }
                        }
                        Step::Mouse { action, x, y, pointer, steps, .. } => {
                            let page = self.main_document(w.job.page).map_err(|e| w.job.fail(e))?;
                            let attempt = mouse_step(&page, *action, *x, *y, *pointer, *steps);
                            if matches!(attempt, Attempt::Done(_)) {
                                self.thread.browser.checkpoint();
                            }
                            (attempt, Some(page))
                        }
                        Step::Keyboard { press, text, modifiers, .. } => {
                            let page = self.main_document(w.job.page).map_err(|e| w.job.fail(e))?;
                            let attempt = keyboard_step(&page, press.as_deref(), text.as_deref(), *modifiers);
                            self.thread.browser.checkpoint();
                            (attempt, Some(page))
                        }
                        _ => {
                            let page = self.main_document(w.job.page).map_err(|e| w.job.fail(e))?;
                            let span = if matches!(&step, Step::Check { .. }) {
                                w.job.trace_attempt("check_attempt")
                            } else {
                                None
                            };
                            let attempted = self.attempt(pid, &page, &step);
                            if let Some(span) = span {
                                span.finish(attempted.as_ref().ok().map(|(attempt, _)| attempt));
                            }
                            let (attempt, scope) = attempted.map_err(|e| w.job.fail(e))?;
                            (attempt, Some(scope))
                        }
                    };
                    match attempt {
                        Attempt::Done(value) => self.finish_step(&mut w, &step, StepJson::Value(value), before, turn),
                        Attempt::DoneRaw(raw) => self.finish_step(&mut w, &step, StepJson::Raw(raw), before, turn),
                        Attempt::Continue(seq) => {
                            let (hop, at) = match seq.stability_frame() {
                                Some(frame) => (Some(frame), now),
                                None => (None, self.turn_end(pid)),
                            };
                            w.phase = Phase::Act { seq: Some(seq), before, hop, at, check_nav: false };
                            return Ok(Drive::Park(Box::new(w)));
                        }
                        Attempt::RetrySoon(reason) => {
                            let mut parked = self.park_retry(w, &step, timeout, page.as_ref(), reason, now)?;
                            if let Drive::Park(waiter) = &mut parked {
                                waiter.poll_at = Some(now + TURN);
                            }
                            return Ok(parked);
                        }
                        Attempt::Retry(reason) => {
                            return self.park_retry(w, &step, timeout, page.as_ref(), reason, now);
                        }
                    }
                }
            }
        }
    }

    /// A step's result is in: settle after an action (and a `route`), or
    /// give an action or `eval` that does not settle one event-loop turn so
    /// what it queued (a `setTimeout(save, 0)` from a blur, the `scroll`
    /// event of a focus that revealed its element) runs before the next
    /// step, unless it queued nothing (`turn` is false: an `eval` that only
    /// read); other steps go straight on.
    fn finish_step(&mut self, w: &mut Waiter, step: &Step, value: StepJson, before: Option<u64>, turn: bool) {
        if let Step::Read { key: Some(key), .. }
        | Step::Eval { key: Some(key), .. }
        | Step::Download { key: Some(key), .. }
        | Step::DownloadCount { key: Some(key) }
        | Step::Popup { key: Some(key) }
        | Step::Held { key: Some(key), .. } = step
        {
            w.job.reads.insert(key.clone(), value.clone());
        } else if let Step::Request(RequestMatch { key: Some(key), response_body, .. }) = step {
            let read = if *response_body {
                match &value {
                    StepJson::Value(v) => StepJson::Value(v.get("responseBody").cloned().unwrap_or(Value::Null)),
                    _ => value.clone(),
                }
            } else {
                value.clone()
            };
            w.job.reads.insert(key.clone(), read);
        } else if let Step::MatchScreenshot(shot) = step {
            if let Some(key) = &shot.key {
                w.job.reads.insert(key.clone(), value.clone());
            }
        }
        w.job.results.push(value);
        let now = Instant::now();
        match before {
            Some(after) => {
                // Frames the action's follow-up work asks for run once idle.
                pyro_browser::note_client_activity();
                w.phase = Phase::Settle { after, since: now, until: now + SETTLE_MAX, updates: SETTLE_UPDATES, navigating: false, requests: false };
            }
            None if turn
                && matches!(
                    step,
                    Step::Act { .. }
                        | Step::Mouse { .. }
                        | Step::Keyboard { .. }
                        | Step::Route { .. }
                        | Step::Viewport { .. }
                        | Step::Media { .. }
                        | Step::Eval { .. }
                        | Step::AdvanceTime { .. }
                ) =>
            {
                let check_nav = matches!(
                    step,
                    Step::Act { settle: Settle::Navigation, .. }
                        | Step::Mouse { settle: Settle::Navigation, .. }
                        | Step::Keyboard { settle: Settle::Navigation, .. }
                        | Step::Route { settle: Settle::Navigation, .. }
                        | Step::Viewport { settle: Settle::Navigation, .. }
                        | Step::Media { settle: Settle::Navigation, .. }
                        | Step::Eval { .. }
                );
                let pid = w.job.pid;
                if check_nav && self.thread.browser.page_work(pid).is_some_and(|work| work.navigations > 0) {
                    w.phase = Phase::Navigate;
                    return;
                }
                // The scroll steps the page owes run in this turn instead of
                // at the frame interval: the `scroll` event of a `focus` that
                // revealed its element is the step's own, and 16 ms later it
                // would arrive inside a later step (after that one opened a
                // popover that closes when its trigger's container scrolls).
                if self.thread.browser.page_work(pid).is_some_and(|work| work.scrolls > 0) {
                    self.thread.browser.update_rendering(pid);
                }
                w.phase = Phase::Act { seq: None, before: None, hop: None, at: self.turn_end(pid), check_nav };
                if matches!(step, Step::Eval { .. }) {
                    w.job.trace_post_eval_turn_start();
                }
            }
            None => {
                if !turn {
                    w.job.trace_post_eval_turn_skipped();
                }
                self.next_step(w)
            }
        }
    }

    /// A step that cannot finish yet: fails once past its deadline, else
    /// parks until the document it searched changes (an action step also
    /// until [`ACT_POLL`] passed; URL, route, hold and page steps poll only).
    fn park_retry(
        &self,
        mut w: Waiter,
        step: &Step,
        timeout: Duration,
        page: Option<&Rc<PageDom>>,
        reason: String,
        now: Instant,
    ) -> CdpResult<Drive> {
        if now >= w.step_deadline {
            let error =
                CdpError::server(format!("timed out after {} ms: {}: {reason}", timeout.as_millis(), step.describe()));
            return Err(w.job.fail(error));
        }
        if let Some(page) = page {
            w.seen = page.dom.borrow().version();
            w.doc = Rc::downgrade(page);
        }
        w.poll_at = if matches!(
            step,
            Step::Url(_) | Step::Route { .. } | Step::Release { .. } | Step::Held { .. } | Step::Page { .. }
        ) {
            Some(Instant::now() + URL_POLL)
        } else if matches!(step, Step::Act { .. }) {
            // An element that is outside the viewport, covered or moving gets
            // there through animations, transitions and scrolling as well as
            // DOM changes: tried again on a timer too, as Playwright's retries
            // are (20, 100, 100, then 500 ms apart).
            Some(Instant::now() + ACT_POLL)
        } else {
            None
        };
        w.reason = reason;
        w.phase = Phase::Try;
        Ok(Drive::Park(Box::new(w)))
    }

    /// When the event-loop turn starting now may end (the marker task goes
    /// in then): after [`TURN`] when the page has an animation frame or a
    /// timer due soon that the turn must let run; at once otherwise, the
    /// marker still running behind every queued task. ResizeObserver work
    /// does not lengthen it: a delivery is a queued task, and a gather that
    /// waits out its pacing interval is not due within the turn.
    fn turn_end(&self, pid: PageId) -> Instant {
        let now = Instant::now();
        match self.thread.browser.page_work(pid) {
            Some(w) if w.frames == 0 && self.thread.browser.page_timeouts_due(pid, TURN) == 0 => now,
            _ => now + TURN,
        }
    }

    /// A marker set from a task posted behind the tasks queued now.
    fn marker(&self) -> Rc<Cell<bool>> {
        let done = Rc::new(Cell::new(false));
        post_marker(self.thread.browser.scheduler(), done.clone(), MARKER_HOPS);
        done
    }

    /// The next download of the run not returned yet; saved under its
    /// suggested name in `save_to` when given.
    fn next_download(&mut self, job: &mut Job, save_to: Option<&str>) -> Attempt {
        let Some(state) = self.pages.get(&job.page) else { return Attempt::Retry("page is gone".into()) };
        let Some(record) = state.downloads.get(job.downloads_from).cloned() else {
            return Attempt::Retry("no download yet".into());
        };
        job.downloads_from += 1;
        let mut out = json!({ "url": record.url, "filename": record.filename });
        match &record.body {
            Ok(bytes) => {
                out["size"] = json!(bytes.len());
                if bytes.len() <= 64 * 1024 {
                    if let Ok(text) = std::str::from_utf8(bytes) {
                        out["text"] = json!(text);
                    }
                }
                if let Some(dir) = save_to {
                    let name = std::path::Path::new(&record.filename)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| "download".into());
                    let path = std::path::Path::new(dir).join(name);
                    match std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, bytes)) {
                        Ok(()) => out["path"] = json!(path.to_string_lossy()),
                        Err(e) => out["error"] = json!(format!("save failed: {e}")),
                    }
                }
            }
            Err(e) => out["error"] = json!(e),
        }
        Attempt::Done(out)
    }

    /// The next popup this page opened during the run, not returned yet.
    fn next_popup(&mut self, job: &mut Job) -> Attempt {
        let Some((i, record)) = self
            .popups
            .iter()
            .enumerate()
            .skip(job.popups_from)
            .find(|(_, p)| p.opener == job.page)
            .map(|(i, p)| (i, p.clone()))
        else {
            return Attempt::Retry("no popup yet".into());
        };
        job.popups_from = i + 1;
        let url =
            self.pages.get(&record.page).and_then(|s| self.thread.browser.page(s.id)).map(|p| p.main_frame.url.clone());
        Attempt::Done(json!({ "targetId": record.target_id, "url": url }))
    }

    /// Registers a mock on the page's browser context and makes sure the
    /// context's interceptor sees it.
    fn register_mock(&mut self, page: PageKey, spec: &MockSpec) -> CdpResult<Attempt> {
        let context = self.pages.get(&page).ok_or_else(|| CdpError::server("page is gone"))?.context;
        let headers = super::mocks::headers_for(spec.content_type.as_deref(), spec.default_type, &spec.headers)
            .map_err(CdpError::invalid_params)?;
        let patch = spec
            .patch
            .as_ref()
            .map(|p| {
                let extra = p
                    .headers
                    .iter()
                    .map(|(k, v)| match v {
                        Value::String(s) => Ok((k.clone(), s.clone())),
                        other => Err(format!("patch header {k} must be a string, got {other}")),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let mut headers = http::HeaderMap::new();
                super::mocks::extend_headers(&mut headers, &extra)?;
                Ok::<_, String>(super::mocks::ResponsePatch {
                    status: p.status,
                    headers,
                    json: p.json.clone(),
                    body: p.body.as_ref().map(|b| bytes::Bytes::from(b.clone())),
                })
            })
            .transpose()
            .map_err(CdpError::invalid_params)?;
        let rule = super::mocks::MockRule {
            id: 0,
            url: spec.url.clone(),
            method: spec.method.clone(),
            status: spec.status,
            headers,
            body: bytes::Bytes::from(spec.body.clone()),
            delay: spec.delay,
            abort: spec.abort.clone(),
            times: spec.times,
            passthrough: spec.passthrough,
            hold: spec.hold.clone(),
            responds: spec.responds,
            patch,
        };
        let mocks = self.contexts.get(&context).ok_or_else(|| CdpError::server("context is gone"))?.mocks.clone();
        let id = mocks.add(rule);
        self.update_fetch_interceptors();
        Ok(Attempt::Done(json!({ "mockId": id, "mocks": mocks.len() })))
    }

    /// Releases what the context's mocks hold under `name`: how many
    /// replies, and the requests among them whose response goes straight to
    /// the page. `None` while nothing is held (the step polls).
    fn release_hold(
        &mut self,
        page: PageKey,
        name: &str,
        body: Option<&str>,
    ) -> CdpResult<Option<(usize, Vec<pyro_net::RequestId>)>> {
        let context = self.pages.get(&page).ok_or_else(|| CdpError::server("page is gone"))?.context;
        let mocks = &self.contexts.get(&context).ok_or_else(|| CdpError::server("context is gone"))?.mocks;
        let released = mocks
            .release(name, body.map(|body| bytes::Bytes::copy_from_slice(body.as_bytes())).as_ref())
            .map_err(CdpError::invalid_params)?;
        Ok(Some(released).filter(|(count, _)| *count > 0))
    }

    fn remove_mocks(&mut self, page: PageKey, url: Option<&Pattern>) -> CdpResult<usize> {
        let context = self.pages.get(&page).ok_or_else(|| CdpError::server("page is gone"))?.context;
        let mocks = self.contexts.get(&context).ok_or_else(|| CdpError::server("context is gone"))?.mocks.clone();
        let removed = mocks.remove(url);
        self.update_fetch_interceptors();
        Ok(removed)
    }

    /// Evaluates `src` in the page's main world; its JSON value, or the
    /// settlement of the promise it returned (as `page.evaluate` awaits one).
    fn eval_step(&mut self, pid: PageId, src: &str, trace: Option<RunStageContext>) -> CdpResult<Evaluated> {
        let realm = self
            .thread
            .browser
            .page(pid)
            .and_then(|p| p.main_frame.main_realm().cloned())
            .ok_or_else(|| CdpError::server("page has no realm"))?;
        let api = trace.map(|context| context.span("eval_api"));
        let value = {
            let scope = realm.scope().map_err(super::remote::js_to_cdp)?;
            // The driver's code is exempt from the page's Trusted Types eval checks.
            match scope.compile_exempt(|| scope.eval(src, Some("pyro-run"), 1)) {
                Ok(v) if super::runtime::is_thenable(v) => {
                    let settled: Settlement = Rc::new(RefCell::new(None));
                    let (ok, err) = (settled.clone(), settled.clone());
                    scope
                        .then(
                            v,
                            move |_, v| *ok.borrow_mut() = Some(Ok(StepJson::Raw(raw_json_of(v)))),
                            move |s, v| *err.borrow_mut() = Some(Err(JsException::from_value(s, v).message)),
                        )
                        .map_err(super::remote::js_to_cdp)?;
                    Evaluated::Pending(settled)
                }
                Ok(v) => Evaluated::Value(StepJson::Raw(raw_json_of(v))),
                Err(e) => return Err(self.script_error(&scope, e)),
            }
        };
        if let Some(api) = api {
            api.finish(if matches!(&value, Evaluated::Pending(_)) { "pending" } else { "done" });
        }
        let checkpoint = trace.map(|context| context.span("eval_checkpoint"));
        self.thread.browser.checkpoint();
        if let Some(checkpoint) = checkpoint {
            checkpoint.finish("done");
        }
        Ok(value)
    }

    /// Calls the function `src` evaluates to in the realm of `doc` with the
    /// matched element (or the array of them, `all`) and the JSON `arg`.
    fn call_step(
        &mut self,
        page: PageKey,
        doc: &Rc<PageDom>,
        src: &str,
        call: &EvalCall,
        nodes: &[NodeId],
    ) -> CdpResult<Evaluated> {
        let realm = self
            .with_frame_of_document(page, doc, |f| f.main_realm().cloned())
            .flatten()
            .ok_or_else(|| CdpError::server("the element's frame has no realm"))?;
        let value = {
            let scope = realm.scope().map_err(super::remote::js_to_cdp)?;
            let threw = |scope: &pyro_js::Scope<'_>, e: pyro_js::JsError| self.script_error(scope, e);
            let mut args = pyro_js::RootedVec::new();
            if call.locator.is_some() {
                if call.all {
                    let list = scope.array(&[]).map_err(super::remote::js_to_cdp)?;
                    for (i, id) in nodes.iter().enumerate() {
                        let el = pyro_webapi::wrap_node(&scope, doc, *id).map_err(super::remote::js_to_cdp)?;
                        list.set_index(i as u32, el.value()).map_err(super::remote::js_to_cdp)?;
                    }
                    args.push(&scope, list.value());
                } else {
                    let el = pyro_webapi::wrap_node(&scope, doc, nodes[0]).map_err(super::remote::js_to_cdp)?;
                    args.push(&scope, el.value());
                }
            }
            let arg = match &call.arg {
                Some(arg) => scope.parse_json(arg.get()).unwrap_or_else(|| scope.undefined()),
                None => scope.undefined(),
            };
            args.push(&scope, arg);
            // Uses pyro-js's per-realm compiled function cache (`realm.fn_cache`),
            // which respects `is_lingering()` and cleans up on realm teardown.
            let v = scope.compile_exempt(|| scope.call_function_rooted(src, None, &args)).map_err(|e| match &e {
                pyro_js::JsError::Type(m) if m == "Given expression does not evaluate to a function" => {
                    CdpError::invalid_params("eval: the expression is not a function")
                }
                _ => threw(&scope, e),
            })?;
            if super::runtime::is_thenable(v) {
                let settled: Settlement = Rc::new(RefCell::new(None));
                let (ok, err) = (settled.clone(), settled.clone());
                scope
                    .then(
                        v,
                        move |_, v| *ok.borrow_mut() = Some(Ok(StepJson::Raw(raw_json_of(v)))),
                        move |s, v| *err.borrow_mut() = Some(Err(JsException::from_value(s, v).message)),
                    )
                    .map_err(super::remote::js_to_cdp)?;
                Evaluated::Pending(settled)
            } else {
                Evaluated::Value(StepJson::Raw(raw_json_of(v)))
            }
        };
        self.thread.browser.checkpoint();
        Ok(value)
    }

    /// A `request` step against the requests the run saw so far.
    fn match_request(&self, job: &Job, m: &RequestMatch) -> Attempt {
        let log = self.pages.get(&job.page).and_then(|p| p.network.log.as_ref());
        let (Some(log), Some(from)) = (log, job.log_from) else {
            return Attempt::Retry("the page has no request log".into());
        };
        let from = if m.scope == Some(RequestScope::Context) {
            if log.history_truncated() {
                return Attempt::Retry(
                    "context request history was truncated; an exact assertion is unavailable".into(),
                );
            }
            0
        } else {
            from
        };
        let matching: Vec<_> = log.since(from).iter().filter(|r| m.accepts(r)).collect();
        let started = m.state == Some(RequestState::Started);
        let finished: Vec<_> = matching.iter().copied().filter(|r| r.done).collect();
        if let Some(n) = m.count {
            let status_matches = matching.iter().all(|r| m.status.as_ref().is_none_or(|s| s.accepts(r.status)));
            return if matching.len() == n && (started || finished.len() == n) && status_matches {
                Attempt::Done(json!({ "count": n }))
            } else if !status_matches {
                Attempt::Retry(format!(
                    "matching request status differs: {}",
                    matching.last().map(|r| r.to_json()).unwrap_or(Value::Null)
                ))
            } else if started {
                Attempt::Retry(format!("{} matching requests started, want {n}", matching.len()))
            } else {
                Attempt::Retry(format!("{} matching requests ({} finished), want {n}", matching.len(), finished.len()))
            };
        }
        let candidates = if started { &matching } else { &finished };
        match candidates.iter().rev().find(|r| m.status.as_ref().is_none_or(|s| s.accepts(r.status))) {
            Some(r) if m.response_body && !r.has_response_body() && r.error.is_none() => Attempt::Retry(
                "the matching response's body was not kept (it ended before the run asked for bodies)".into(),
            ),
            Some(r) if m.response_body => Attempt::Done(r.to_json_with_body()),
            Some(r) => Attempt::Done(r.to_json()),
            None => Attempt::Retry(match candidates.last() {
                Some(r) => format!("last match was {}", r.to_json()),
                None if matching.is_empty() => "no matching request yet".into(),
                None => "the matching request is still in flight".into(),
            }),
        }
    }

    /// Makes `target` the page the following steps drive, keeping where the
    /// run left the current one (its request log and downloads).
    fn switch_page(&mut self, job: &mut Job, target: &str) -> Attempt {
        let id = match job.reads.get(target) {
            Some(StepJson::Value(read)) => read["targetId"].as_str().unwrap_or(target).to_owned(),
            _ => target.to_owned(),
        };
        let context = self.pages.get(&job.home).map(|s| s.context);
        let found = if target == "main" {
            Some(job.home)
        } else {
            self.pages.iter().find_map(|(key, state)| {
                let page = self.thread.browser.page(state.id)?;
                (Some(state.context) == context && page.main_frame.id.0 == id).then_some(*key)
            })
        };
        let Some(key) = found else { return Attempt::Retry(format!("no page {id} in this context")) };
        let Some(state) = self.pages.get_mut(&key) else { return Attempt::Retry("page is gone".into()) };
        let url = self.thread.browser.page(state.id).map(|p| p.main_frame.url.clone());
        if key != job.page {
            let cursor = match job.parked.iter().position(|c| c.page == key) {
                Some(i) => job.parked.swap_remove(i),
                None => {
                    // The run records this page's requests from here on.
                    let log_from = match &state.network.log {
                        Some(log) => log.seq(),
                        None => {
                            state.network.log = Some(Default::default());
                            0
                        }
                    };
                    PageCursor {
                        page: key,
                        pid: state.id,
                        log_from: Some(log_from),
                        downloads_from: state.downloads.len(),
                    }
                }
            };
            let left = PageCursor {
                page: std::mem::replace(&mut job.page, cursor.page),
                pid: std::mem::replace(&mut job.pid, cursor.pid),
                log_from: std::mem::replace(&mut job.log_from, cursor.log_from),
                downloads_from: std::mem::replace(&mut job.downloads_from, cursor.downloads_from),
            };
            job.parked.push(left);
            self.update_network_subscriptions();
        }
        Attempt::Done(json!({ "targetId": id_of(&self.thread.browser, job.pid), "url": url }))
    }

    /// The requests a run saw on the page it started on, for its reply,
    /// after those an earlier run reported unfinished that have finished
    /// since ([`super::network::RequestLog::report_since`]).
    fn logged_requests(&mut self, job: &Job) -> Vec<Value> {
        let (page, from) = match job.parked.iter().find(|c| c.page == job.home) {
            Some(c) => (c.page, c.log_from),
            None => (job.page, job.log_from),
        };
        let log = self.pages.get_mut(&page).and_then(|p| p.network.log.as_mut());
        match (log, from) {
            (Some(log), Some(from)) => log.report_since(from),
            _ => Vec::new(),
        }
    }

    fn next_step(&mut self, w: &mut Waiter) {
        w.job.trace_step_end();
        w.job.index += 1;
        w.phase = Phase::Try;
        if let Some((_, timeout)) = w.job.steps.get(w.job.index) {
            w.step_deadline = deadline_after(Instant::now(), *timeout);
        }
    }

    fn driver_query(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        #[derive(Serialize)]
        struct QueryValue<T: Serialize> {
            value: T,
        }
        #[derive(Serialize)]
        struct RectOut {
            x: f64,
            y: f64,
            width: f64,
            height: f64,
        }
        #[derive(Serialize)]
        struct ErrorObj<'a> {
            error: &'a str,
        }

        let mut p: QueryParams = cmd.command.params()?;
        let read = p.read()?;
        self.bind_locator(cmd, &mut p.locator)?;
        let page = self.main_document(cmd.page)?;
        match p.mode.as_deref() {
            None | Some("default") => {}
            Some("ai") if read == Read::Aria => {
                let pid = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
                return match self.read_aria_ai(pid, &page, &p.locator, &p.frame_seqs.unwrap_or_default())? {
                    Attempt::Done(v) => {
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &QueryValue { value: v },
                            Some(cmd.session_id),
                        )));
                        Ok(None)
                    }
                    Attempt::DoneRaw(raw) => {
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &QueryValue { value: raw },
                            Some(cmd.session_id),
                        )));
                        Ok(None)
                    }
                    _ => Err(CdpError::server(format!("{} matched no element", p.locator.describe()))),
                };
            }
            Some("agent") if read == Read::Aria => {
                let opts = p.agent.unwrap_or_default();
                return match self.read_aria_agent(&page, &p.locator, &opts)? {
                    Attempt::DoneRaw(raw) => {
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &QueryValue { value: &*raw },
                            Some(cmd.session_id),
                        )));
                        Ok(None)
                    }
                    Attempt::Done(v) => {
                        self.collector.push(Queued::Frame(msg::result_frame(
                            cmd.command.id,
                            &QueryValue { value: v },
                            Some(cmd.session_id),
                        )));
                        Ok(None)
                    }
                    _ => Err(CdpError::server(format!("{} matched no element", p.locator.describe()))),
                };
            }
            Some(_) => return Err(CdpError::invalid_params("mode must be default, ai, or agent for an aria read")),
        }
        if read == Read::Count {
            let found = p.locator.resolve(&page, &self.waiters.selectors)?;
            self.collector.push(Queued::Frame(msg::result_frame(
                cmd.command.id,
                &QueryValue { value: found.len() },
                Some(cmd.session_id),
            )));
            return Ok(None);
        }
        if p.all {
            let found = p.locator.resolve(&page, &self.waiters.selectors)?;
            let values: Vec<Value> =
                found.iter().map(|&el| read_value(&page, el, read, p.property.as_deref())).collect();
            self.collector.push(Queued::Frame(msg::result_frame(
                cmd.command.id,
                &QueryValue { value: values },
                Some(cmd.session_id),
            )));
            return Ok(None);
        }
        let el = p
            .locator
            .resolve_single(&page, &self.waiters.selectors)?
            .ok_or_else(|| CdpError::server(format!("{} matched no element", p.locator.describe())))?;
        let prop = p.property.as_deref();
        let frame = match read {
            Read::Count => msg::result_frame(cmd.command.id, &QueryValue { value: Value::Null }, Some(cmd.session_id)),
            Read::Aria => match super::aria_snapshot::aria_tree_raw(&page, el) {
                Ok(raw) => msg::result_frame(cmd.command.id, &QueryValue { value: &*raw }, Some(cmd.session_id)),
                Err(e) => {
                    msg::result_frame(cmd.command.id, &QueryValue { value: ErrorObj { error: &e } }, Some(cmd.session_id))
                }
            },
            Read::Attribute => {
                let dom = page.dom.borrow();
                let val = prop.and_then(|p| attr(&dom, el, p));
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::TextContent => {
                let val = page.dom.borrow().text_content(el).ok().flatten();
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Text => {
                let val = normalize(&text_of(&page.dom.borrow(), el));
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Value => {
                let val = page.dom.borrow().value(el).unwrap_or_default();
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Visible => {
                let val = is_visible(&page, el);
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Checked => {
                let val = checked_state(&page.dom.borrow(), el, true);
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Enabled => {
                let val = !disabled(&page.dom.borrow(), el);
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Editable => {
                let val = is_editable(&page.dom.borrow(), el);
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Focused => {
                let val = page.dom.borrow().focused(page.document()).ok().flatten() == Some(el);
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Css => match prop {
                Some(p) => {
                    let val = page.layout().computed_style_value(&page.dom.borrow(), el, &css_property(p));
                    msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
                }
                None => msg::result_frame(cmd.command.id, &QueryValue { value: Value::Null }, Some(cmd.session_id)),
            },
            Read::Name => {
                let val = accessible_name(&page.dom.borrow(), &page.layout(), page.document(), el);
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::InnerText => {
                let dom = page.dom.borrow();
                let val = dom
                    .inner_text(page.layout().style(), el)
                    .unwrap_or_else(|_| dom.text_content(el).ok().flatten().unwrap_or_default());
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::InnerHtml => {
                let val = page.dom.borrow().inner_html(el).unwrap_or_default();
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
            Read::Box => {
                let val = visible_box(&page, el).map(|r| RectOut { x: r.x, y: r.y, width: r.width, height: r.height });
                msg::result_frame(cmd.command.id, &QueryValue { value: val }, Some(cmd.session_id))
            }
        };
        self.collector.push(Queued::Frame(frame));
        Ok(None)
    }

    /// `Pyro.cancelRun`: answers `session`'s runs (`Pyro.run`, `act`,
    /// `expect`, `idle`) and its `awaitPromise` evaluations still waiting
    /// with an error saying they were cancelled ([`Waiter::cancelled`]). The
    /// pages stay as they are: a navigation, render or promise under way goes
    /// on unobserved. A run whose script was running when this arrived was
    /// stopped by the watchdog check already ([`RunningCommand::cancels`])
    /// and answered, or waits here now. Replies are queued ahead of this
    /// command's. How many commands it answered (or stopped); with nothing in
    /// flight, none.
    fn cancel_runs(&mut self, session: &str) -> usize {
        let (cancelled, waiting): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.waiters.list).into_iter().partition(|w| w.job.session == session);
        self.waiters.list = waiting;
        let stopped = self.running.take_stopped(session);
        let mut count = usize::from(stopped.is_some_and(|id| !cancelled.iter().any(|w| w.job.id == id)));
        for w in cancelled {
            let error = w.cancelled(&self.thread.browser, false);
            self.collector.push(Queued::Frame(msg::error_frame(Some(w.job.id), &error, Some(&w.job.session))));
            count += 1;
        }
        count += self.pending.fail_session(session, &CdpError::server("cancelled: waiting for the promise to settle"));
        self.collector.dialogs.driver_busy.set(!self.waiters.list.is_empty());
        count
    }

    /// A run's script failed: what its step fails with. A script a
    /// `Pyro.cancelRun` stopped says the run was cancelled.
    fn script_error(&self, scope: &pyro_js::Scope<'_>, error: pyro_js::JsError) -> CdpError {
        if matches!(error, pyro_js::JsError::Terminated) && self.running.stopped_now() {
            return CdpError::server("cancelled: the script it ran was still running and was stopped");
        }
        CdpError::server(format!("threw: {}", error.details(scope).message))
    }

    /// Drives the waiters that can make progress and replies to those that
    /// finished or failed. Replies are queued behind the events the steps
    /// produced.
    pub(super) fn service_waiters(&mut self) {
        if self.waiters.list.is_empty() {
            self.waiters.log_changed = false;
            return;
        }
        let now = Instant::now();
        let sessions = &self.sessions;
        let running = self.running.clone();
        self.waiters.list.retain(|w| {
            let answered = running.was_answered(&w.job.session, w.job.id);
            if answered {
                running.forget_answered(&w.job.session, w.job.id);
            }
            sessions.contains_key(w.job.session.as_str()) && !answered
        });
        let browser = &self.thread.browser;
        let log_changed = std::mem::take(&mut self.waiters.log_changed);
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiters.list)
            .into_iter()
            .partition(|w| w.ready(browser, now) || (log_changed && w.waits_on_log()));
        self.waiters.list = waiting;
        // Clear ready waiters from `running.deadlines` before driving them so
        // an actively running step cannot be expired by its stale parked deadline.
        self.publish_deadlines();
        let multi_ready = ready.len() > 1;
        for w in ready {
            let (id, session) = (w.job.id, w.job.session.clone());
            let session_rc = self
                .sessions
                .get(session.as_str())
                .map(|s| s.id.clone())
                .unwrap_or_else(|| Rc::from(session.as_str()));
            let _running = self.running.enter(session_rc, id);
            w.job.trace_driving(Instant::now());
            let frame = match self.drive(w) {
                Ok(Drive::Park(w)) => {
                    w.trace_wait(&self.thread.browser, Instant::now());
                    self.waiters.list.push(*w);
                    if multi_ready {
                        self.publish_deadlines();
                    }
                    continue;
                }
                Ok(Drive::Done(value)) => msg::result_frame(id, &value, Some(&session)),
                Err(error) => msg::error_frame(Some(id), &error, Some(&session)),
            };
            // Answered by the watchdog while a script held the thread.
            if self.running.was_answered(&session, id) {
                self.running.forget_answered(&session, id);
                continue;
            }
            self.collector.push(Queued::Frame(frame));
        }
        self.collector.dialogs.driver_busy.set(!self.waiters.list.is_empty());
        self.publish_deadlines();
    }

    /// Tells the connection's watchdog when each parked run's current step
    /// times out ([`RunningCommand::expired`]).
    pub(super) fn publish_deadlines(&self) {
        if self.waiters.list.is_empty() {
            let mut deadlines = self.running.deadlines.borrow_mut();
            if !deadlines.is_empty() {
                deadlines.clear();
            }
            return;
        }
        let deadlines = self
            .waiters
            .list
            .iter()
            .filter_map(|w| {
                let (step, timeout) = w.job.steps.get(w.job.index)?;
                // Only phases that actually fail on `step_deadline` may be
                // failed by the watchdog: post-step turns (`Phase::Act`),
                // bounded settle/deliver waits, and `Step::Idle` advance or
                // return `{ settled: false }` instead of timing out.
                if matches!(
                    w.phase,
                    Phase::Act { .. } | Phase::Settle { navigating: false, .. } | Phase::Deliver { .. }
                ) || matches!(step.as_ref(), Step::Idle)
                {
                    return None;
                }
                let what = step.describe();
                let message = if w.job.single {
                    format!("timed out after {} ms: {what}: page JavaScript kept the browser busy", timeout.as_millis())
                } else {
                    format!(
                        "step {} ({what}): timed out after {} ms: {what}: page JavaScript kept the browser busy",
                        w.job.index,
                        timeout.as_millis()
                    )
                };
                let settled = match &w.phase {
                    Phase::Await(settled) => Some(settled.clone()),
                    _ => None,
                };
                let session = self
                    .sessions
                    .get(w.job.session.as_str())
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| Rc::from(w.job.session.as_str()));
                Some(PublishedDeadline {
                    session,
                    id: w.job.id,
                    at: w.step_deadline,
                    message,
                    settled,
                })
            })
            .collect();
        *self.running.deadlines.borrow_mut() = deadlines;
    }
}

/// A page's target id (its main frame id).
fn id_of(browser: &Browser, pid: PageId) -> Option<String> {
    browser.page(pid).map(|p| p.main_frame.id.0.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_timeouts_have_no_upper_bound() {
        assert_eq!(timeout_of(None, None), Duration::from_millis(DEFAULT_TIMEOUT_MS));
        assert_eq!(timeout_of(None, Some(0)), Duration::ZERO);
        // Longer than the 600 s cap there used to be (Playwright has none).
        assert_eq!(timeout_of(Some(900_000), Some(1)), Duration::from_secs(900));
        // The wright's "no limit" (2^31 - 1 ms), and more than any clock counts.
        let now = Instant::now();
        assert!(deadline_after(now, timeout_of(Some((1 << 31) - 1), None)) > now + Duration::from_secs(86_400 * 24));
        assert!(deadline_after(now, timeout_of(Some(u64::MAX), None)) > now + Duration::from_secs(86_400 * 365));
        assert_eq!(deadline_after(now, Duration::ZERO), now);
    }

    #[test]
    fn an_unknown_key_fails_the_step_when_it_is_read() {
        let step = |value: &str| {
            serde_json::from_value::<ActParams>(
                json!({ "locator": { "css": "body" }, "action": "press", "value": value }),
            )
            .unwrap()
            .step(Settle::None)
        };
        assert!(step("Alt+KeyD").is_ok());
        assert!(step("Control+Shift++").is_ok());
        let error = step("Shift+NoSuchKey").err().unwrap();
        assert_eq!(error.message, "Unknown key: \"NoSuchKey\"");
    }

    #[test]
    fn regex_literal_extraction_is_sound() {
        assert_eq!(
            extract_regex_literals("Product 99[05] description", ""),
            Some(RegexPrefilter {
                literals: vec!["Product 99".into(), " description".into()],
                raw_tokens: vec!["99".into(), "description".into(), "Product".into()],
                icase: false,
                min_len: 22,
            })
        );
        assert_eq!(
            extract_regex_literals("^pay-1\\d0$", ""),
            Some(RegexPrefilter {
                literals: vec!["pay-1".into()],
                raw_tokens: vec!["pay-1".into()],
                icase: false,
                min_len: 5,
            })
        );
        assert_eq!(
            extract_regex_literals("(foo)?bar", ""),
            Some(RegexPrefilter {
                literals: vec!["bar".into()],
                raw_tokens: vec!["bar".into()],
                icase: false,
                min_len: 3,
            })
        );
        assert_eq!(
            extract_regex_literals("ab{1,3}c", ""),
            Some(RegexPrefilter {
                literals: vec!["ab".into()],
                raw_tokens: vec!["ab".into()],
                icase: false,
                min_len: 2,
            })
        );
        assert_eq!(extract_regex_literals("ab{0,3}c", ""), None);
        assert_eq!(extract_regex_literals("ab?c", ""), None);
        assert_eq!(extract_regex_literals("foo|bar", ""), None);
        assert_eq!(extract_regex_literals("(?i)Order", ""), None);
        assert_eq!(
            extract_regex_literals("Order #\\d+", "i"),
            Some(RegexPrefilter {
                literals: vec!["order #".into()],
                raw_tokens: vec!["order".into()],
                icase: true,
                min_len: 7,
            })
        );
        let pf = extract_regex_literals(r"^Position Closed \u00B7 .* \u00B7 Manual \u00B7 Closed by:", "")
            .expect("prefilter");
        assert!(!pf.literals.iter().any(|l| l.contains("00B7")), "{pf:?}");
        assert!(pf.passes_raw("Position Closed · 2026-01-01 · Manual · Closed by: Admin"));
        assert!(pf.passes("Position Closed · 2026-01-01 · Manual · Closed by: Admin"));
        let pf_brace = extract_regex_literals(r"foo\u{B7}bar\x20baz\p{L}qux", "").expect("prefilter");
        assert_eq!(pf_brace.literals, vec!["foo", "bar", "baz", "qux"]);

        let pf_group_escaped = extract_regex_literals(
            r"/checklist\?.*(filter\[searchQuery\]|filter%5BsearchQuery%5D)=TP-3490",
            "",
        )
        .expect("prefilter");
        assert_eq!(pf_group_escaped.literals, vec!["/checklist?", "=TP-3490"]);
        let pat_group_escaped = Pattern {
            text: r"/checklist\?.*(filter\[searchQuery\]|filter%5BsearchQuery%5D)=TP-3490".into(),
            compiled: Some(
                compile_regex_cached(
                    r"/checklist\?.*(filter\[searchQuery\]|filter%5BsearchQuery%5D)=TP-3490",
                    "",
                )
                .unwrap(),
            ),
        };
        assert!(pat_group_escaped.matches("https://app.test/checklist?page=1&filter[searchQuery]=TP-3490", false));
        assert!(pat_group_escaped.matches("https://app.test/checklist?page=1&filter%5BsearchQuery%5D=TP-3490", false));

        let pf_dot_group = extract_regex_literals(r"foo(a\.b\.c|d)bar", "").expect("prefilter");
        assert_eq!(pf_dot_group.literals, vec!["foo", "bar"]);
        assert!(pf_dot_group.passes_raw("foodbar"));

        let pf_paren_group = extract_regex_literals(r"foo(\(a\)|b)bar", "").expect("prefilter");
        assert_eq!(pf_paren_group.literals, vec!["foo", "bar"]);
        assert!(pf_paren_group.passes_raw("foobbar"));
        assert!(pf_paren_group.passes_raw("foo(a)bar"));
    }

    #[test]
    fn settled_await_deadline_is_not_expired_by_watchdog() {
        let running = RunningCommand::default();
        let past = Instant::now() - Duration::from_secs(1);
        let settled: Settlement = Rc::new(RefCell::new(Some(Ok(StepJson::Value(json!(42))))));
        let unsettled: Settlement = Rc::new(RefCell::new(None));
        *running.deadlines.borrow_mut() = vec![
            PublishedDeadline {
                session: "s1".into(),
                id: 1,
                at: past,
                message: "eval settled".into(),
                settled: Some(settled),
            },
            PublishedDeadline {
                session: "s1".into(),
                id: 2,
                at: past,
                message: "eval pending".into(),
                settled: Some(unsettled),
            },
        ];
        let expired = running.expired(Instant::now());
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].1, 2);
        assert!(!running.was_answered("s1", 1));
        assert!(running.was_answered("s1", 2));
    }

    #[cfg(feature = "render")]
    #[test]
    fn leaf_and_shallow_subtree_accessible_name_fast_path() {
        struct NoFetch;
        impl pyro_render::Fetcher for NoFetch {
            fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
                done(Err(format!("{url}: offline")));
            }
        }
        pyro_layout::install(std::sync::Arc::new(NoFetch));
        let html = r#"<!doctype html><html><head><style>
            .with-before::before { content: "Pre "; }
        </style></head><body>
            <button id=icon_btn><svg aria-hidden="true" width="16" height="16"><path d="M0 0h16v16z"/></svg><span>Save</span></button>
            <button id=block_btn><div>Hello</div><span>World</span></button>
            <button id=pseudo_btn class="with-before"><span>Go</span></button>
            <button id=aria_child_btn><span aria-label="Custom">Text</span></button>
        </body></html>"#;
        let dom_ref = Rc::new(RefCell::new(Dom::new()));
        let doc = pyro_dom::parse::parse_document(&dom_ref, "http://test/", html);
        dom_ref.borrow_mut().set_document_active(doc, true).unwrap();
        let mut layout = Layout::new(doc);
        layout.style_mut().discover_style_elements(&dom_ref.borrow());
        let dom = dom_ref.borrow();
        let style = layout.style();
        let _ = style.may_have_generated_before_after(&dom);
        let pseudo_content = PseudoContent::new();
        let has_labels = std::cell::OnceCell::new();

        let by_id = |id: &str| {
            dom.query_selector(doc, &pyro_dom::select::parse_selectors(&format!("#{id}")).unwrap())
                .unwrap()
                .unwrap()
        };
        let icon_btn = by_id("icon_btn");
        let block_btn = by_id("block_btn");
        let pseudo_btn = by_id("pseudo_btn");
        let aria_child_btn = by_id("aria_child_btn");

        let pat_save = Pattern { text: "Save".into(), compiled: None };
        let prep_save = PreparedPattern::new(&pat_save, true);
        let pat_other = Pattern { text: "Cancel".into(), compiled: None };
        let prep_other = PreparedPattern::new(&pat_other, true);
        let pat_hello_world = Pattern { text: "Hello World".into(), compiled: None };
        let prep_hw = PreparedPattern::new(&pat_hello_world, true);

        assert_eq!(
            try_match_leaf_accessible_name(&dom, doc, style, &pseudo_content, false, &has_labels, icon_btn, "button", &prep_save),
            Some(true)
        );
        assert_eq!(
            try_match_leaf_accessible_name(&dom, doc, style, &pseudo_content, false, &has_labels, icon_btn, "button", &prep_other),
            Some(false)
        );
        assert_eq!(
            try_match_leaf_accessible_name(&dom, doc, style, &pseudo_content, false, &has_labels, block_btn, "button", &prep_hw),
            Some(true)
        );
        // Document has ::before, so pseudo_btn falls back to None, while icon_btn succeeded!
        assert_eq!(
            try_match_leaf_accessible_name(&dom, doc, style, &pseudo_content, false, &has_labels, pseudo_btn, "button", &prep_save),
            None
        );
        // Descendant aria-label falls back to None.
        assert_eq!(
            try_match_leaf_accessible_name(&dom, doc, style, &pseudo_content, false, &has_labels, aria_child_btn, "button", &prep_save),
            None
        );
    }

    #[test]
    fn keyboard_params_accept_press_chord_and_loaded_dom_ready() {
        let (step, _) = serde_json::from_value::<StepParams>(json!({
            "keyboard": { "press": "Control+a" }
        }))
        .unwrap()
        .step(Settle::None)
        .unwrap();
        assert!(matches!(step, Step::Keyboard { press: Some(ref k), .. } if k == "Control+a"));

        let (loaded_step, _) = serde_json::from_value::<StepParams>(json!({
            "loaded": { "domReady": true, "timeout": 1234 }
        }))
        .unwrap()
        .step(Settle::None)
        .unwrap();
        assert!(matches!(loaded_step, Step::Loaded { dom_ready: true }));
    }
}
