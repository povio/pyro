//! Permission elements (WICG "Page Embedded Permission Control", tentative): `<usermedia>`,
//! `<camera>`, `<microphone>`, `<geolocation>` and `<install>`
//! (WPT html/semantics/permission-element).
//!
//! The element is a control the page cannot disguise, and the user's click on it is what asks
//! for the capability. So a click counts only when everything the user saw was true: a trusted
//! click (not `element.click()` or a dispatched event), on the element itself and not on what
//! covers it (a hit test of its box at click time), on an element that is valid (own and
//! ancestors' style keep it legible, it is fully in the viewport and in every clipping
//! ancestor: [`invalid_reason`]) and has been so, in the same place and of the same size, for
//! 500 ms (any change of look or place restarts that cooldown, [`observe`]), in a secure context
//! and in a frame that was handed the feature by name. It then reads the context's setting of
//! each permission it needs: granted, the capture is made as `getUserMedia` makes it
//! (`stream`/`track` event); denied, or undecided (a headless browser shows no prompt, so nobody
//! could grant it), the request is cancelled (`cancel` event, with a `NotAllowedError`). A click
//! that is not the user's fails with an `InvalidStateError` and requests nothing. `:granted`
//! follows the settings.
//!
//! Nothing runs for a page without a permission element: the state map is empty, and the focus
//! gate looks at the element's name only.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pyro_dom::{Dom, NodeId};
use pyro_js::{JsError, Persistent, Scope, Value};
use rustc_hash::FxHashMap;

use crate::event::{EventCore, EventData, EventInterface};
use crate::navigator_extras::{permission_state, PermissionSetting};
use crate::page::PageDom;

/// How long an element must have looked the same (valid, in one place, of one size) before a
/// click on it counts (PEPC's "recently attached" cooldown, so a page cannot slip the control
/// under the pointer and take the click).
const ATTACH_COOLDOWN: Duration = Duration::from_millis(500);

/// WCAG's contrast ratio the label must have against what it is drawn on (PEPC "style_invalid").
const MIN_CONTRAST: f64 = 3.0;

/// What a look at an element saw: its box (quarter pixels) and why it is invalid, if it is.
#[derive(Clone, PartialEq)]
struct Seen {
    rect: [i64; 4],
    reason: &'static str,
}

/// Per-element state, in `PageDom::permission_elements`.
pub(crate) struct Pepc {
    /// When the element last became (or came back to being) something a click may count on.
    attached: Instant,
    /// The last look ([`observe`], or a click).
    seen: Option<Seen>,
    /// `setConstraints`' dictionary.
    constraints: Option<Persistent>,
    /// `stream` of a `<usermedia>`, `track` of a `<camera>` or `<microphone>`.
    result: Option<Persistent>,
    error: Option<Persistent>,
}

impl Pepc {
    /// A new entry, whose cooldown starts now: an element is new to this until it has been seen
    /// for the cooldown (`connected` starts it again when the element is connected).
    fn new() -> Self {
        Pepc { attached: Instant::now(), seen: None, constraints: None, result: None, error: None }
    }
}

pub(crate) type PermissionElements = RefCell<FxHashMap<NodeId, Pepc>>;

/// The element's kind: `Some(local name)` for a permission element.
fn kind_of(dom: &Dom, el: NodeId) -> Option<&'static str> {
    let e = dom.element(el).ok().filter(|e| e.is_html())?;
    ["geolocation", "install", "usermedia", "camera", "microphone"].into_iter().find(|n| &*e.name.local == *n)
}

pub(crate) fn is_permission_element(dom: &Dom, el: NodeId) -> bool {
    kind_of(dom, el).is_some()
}

/// The permissions `el` asks for, by `navigator.permissions` name. A `<usermedia>` always asks
/// for both capture permissions (its `type` only matters in legacy mode); an `<install>` for none.
fn permissions(kind: &str) -> &'static [&'static str] {
    match kind {
        "usermedia" => &["camera", "microphone"],
        "camera" => &["camera"],
        "microphone" => &["microphone"],
        "geolocation" => &["geolocation"],
        _ => &[],
    }
}

/// Focus is for the user: a permission element takes it from script only while the page has
/// user activation (HTML "transient activation", or a CDP user gesture), so a page cannot move
/// focus onto it to have a key press land on it. A pointer press and a key press give the
/// activation before they move focus.
pub(crate) fn focus_refused(page: &PageDom, el: NodeId) -> bool {
    page.dom.try_borrow().is_ok_and(|dom| is_permission_element(&dom, el)) && !page.window_open_user_gesture()
}

/// Drops the entries of nodes that are gone (their elements were collected).
fn prune(page: &PageDom, map: &mut FxHashMap<NodeId, Pepc>) {
    if let Ok(dom) = page.dom.try_borrow() {
        map.retain(|&n, _| dom.is_alive(n));
    }
}

/// An element became connected: its cooldown starts, and `:granted` and the permission changes
/// are followed from now on.
pub(crate) fn connected(page: &Rc<PageDom>, el: NodeId) {
    {
        let mut map = page.permission_elements.borrow_mut();
        prune(page, &mut map);
        let p = map.entry(el).or_insert_with(|| Pepc::new());
        p.attached = Instant::now();
        p.seen = None;
    }
    page.context_services().watch(page);
    refresh_granted(page, el);
}

/// A permission changed in the context (`ContextServices::notify_changed`).
pub(crate) fn permissions_changed(page: &Rc<PageDom>) {
    let elements: Vec<NodeId> = page.permission_elements.borrow().keys().copied().collect();
    for el in elements {
        refresh_granted(page, el);
    }
}

fn all_granted(page: &PageDom, kind: &str) -> bool {
    let wanted = permissions(kind);
    !wanted.is_empty() && wanted.iter().all(|name| permission_state(page, name) == PermissionSetting::Granted)
}

/// `:granted` of `el`: each permission it asks for is granted.
fn refresh_granted(page: &Rc<PageDom>, el: NodeId) {
    let granted = {
        let dom = page.dom.borrow();
        match kind_of(&dom, el) {
            Some(k) if dom.is_connected(el).unwrap_or(false) => all_granted(page, k),
            _ => false,
        }
    };
    let _ = page.dom.borrow_mut().set_granted(el, granted);
}

// ----- validity -------------------------------------------------------------------------------

/// A computed `<color>` as `[r, g, b, a]` (0..255, 0..1) when it is serialized as `rgb()` or
/// `rgba()`, which is how a computed sRGB color reads.
fn parse_color(value: &str) -> Option<[f64; 4]> {
    let inner = value.trim().strip_prefix("rgba(").or_else(|| value.trim().strip_prefix("rgb("))?.strip_suffix(')')?;
    let numbers: Vec<f64> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .map(|t| t.parse::<f64>().ok())
        .collect::<Option<_>>()?;
    match numbers[..] {
        [r, g, b] => Some([r, g, b, 1.0]),
        [r, g, b, a] => Some([r, g, b, a.clamp(0.0, 1.0)]),
        _ => None,
    }
}

/// `top` painted over the opaque `base`.
fn blend(top: [f64; 4], base: [f64; 4]) -> [f64; 4] {
    let a = top[3];
    [top[0] * a + base[0] * (1.0 - a), top[1] * a + base[1] * (1.0 - a), top[2] * a + base[2] * (1.0 - a), 1.0]
}

fn luminance(c: [f64; 4]) -> f64 {
    let channel = |v: f64| {
        let v = v / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2])
}

/// Whether the label's color has too little contrast against what the element is drawn on: its
/// own background, else the nearest ancestor's opaque one (translucent ones in between painted
/// over it), else the white canvas. A color that is not plain sRGB is taken as fine.
fn low_contrast(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    let Some(text) = parse_color(&layout.computed_style_value(dom, el, "color")) else { return false };
    let mut layers: Vec<[f64; 4]> = Vec::new();
    let mut base = [255.0, 255.0, 255.0, 1.0];
    let mut node = Some(el);
    while let Some(n) = node {
        match parse_color(&layout.computed_style_value(dom, n, "background-color")) {
            Some(c) if c[3] >= 1.0 => {
                base = c;
                break;
            }
            Some(c) if c[3] > 0.0 => layers.push(c),
            Some(_) => {}
            None => return false,
        }
        node = dom.parent_element(n).ok().flatten();
    }
    for layer in layers.iter().rev() {
        base = blend(*layer, base);
    }
    let text = blend(text, base);
    let (a, b) = (luminance(text), luminance(base));
    (a.max(b) + 0.05) / (a.min(b) + 0.05) < MIN_CONTRAST
}

/// Why a permission element is invalid now, "" when it is valid (the spec's `invalidReason`):
/// - `illegal_subframe` / `illegal_sandbox`: an `<install>` in a child frame, in a sandboxed one;
/// - `style_invalid`: its own or an ancestor's opacity below 1, an ancestor's transform, filter,
///   clip path or mask (its look could be disguised: Chromium's "locking the PEPC style"; its
///   own are locked by the UA sheet), or a label too faint against its background;
/// - `intersection_out_of_viewport_or_clipped`: not wholly in the viewport and in every
///   ancestor that clips its overflow, or without a box.
///
/// Whether something paints over it is asked at click time ([`occluded`]).
pub(crate) fn invalid_reason(page: &PageDom, el: NodeId) -> &'static str {
    let layout = page.layout();
    let dom = page.dom.borrow();
    if !dom.is_connected(el).unwrap_or(false) {
        return "";
    }
    if kind_of(&dom, el) == Some("install") {
        if page.document_domain_sandboxed() {
            return "illegal_sandbox";
        }
        if page.is_child_frame() {
            return "illegal_subframe";
        }
    }
    let style = |n: NodeId, property: &str| layout.computed_style_value(&dom, n, property);
    let display = style(el, "display");
    let bad_display = !display.is_empty()
        && display != "none"
        && !matches!(
            display.as_str(),
            "block" | "inline-block" | "flow-root" | "flex" | "inline-flex" | "grid" | "inline-grid" | "inline flow-root"
        );
    let faint = |v: String| v.parse::<f64>().is_ok_and(|opacity| opacity < 1.0);
    if bad_display || faint(style(el, "opacity")) || low_contrast(&layout, &dom, el) {
        return "style_invalid";
    }
    let mut ancestors = Vec::new();
    let mut ancestor = dom.parent_element(el).ok().flatten();
    while let Some(a) = ancestor {
        ancestors.push(a);
        if faint(style(a, "opacity")) {
            return "style_invalid";
        }
        for property in ["transform", "translate", "rotate", "scale", "filter", "clip-path", "mask-image"] {
            let v = style(a, property);
            if !v.is_empty() && v != "none" {
                return "style_invalid";
            }
        }
        ancestor = dom.parent_element(a).ok().flatten();
    }
    let rect = layout.bounding_client_rect(&dom, el);
    let inside = |outer_left: f64, outer_top: f64, outer_right: f64, outer_bottom: f64| {
        rect.left() >= outer_left - 0.5
            && rect.top() >= outer_top - 0.5
            && rect.right() <= outer_right + 0.5
            && rect.bottom() <= outer_bottom + 0.5
    };
    let viewport = layout.viewport();
    if rect.width <= 0.0
        || rect.height <= 0.0
        || !inside(0.0, 0.0, viewport.width as f64, viewport.height as f64)
    {
        return "intersection_out_of_viewport_or_clipped";
    }
    let root = dom.document_element(page.document()).ok().flatten();
    for a in ancestors {
        // (The root's and the body's overflow is the viewport's, tested above.)
        if Some(a) == root || dom.element(a).is_ok_and(|e| e.is_html() && &*e.name.local == "body") {
            continue;
        }
        let clips = ["overflow-x", "overflow-y"].into_iter().any(|p| style(a, p) != "visible");
        if clips {
            let r = layout.bounding_client_rect(&dom, a);
            if !inside(r.left(), r.top(), r.right(), r.bottom()) {
                return "intersection_out_of_viewport_or_clipped";
            }
        }
    }
    ""
}

/// Whether `el` is valid and the page may use it: connected, nothing invalidates it, and a
/// secure context (the interfaces are `[SecureContext]`).
pub(crate) fn is_valid(page: &PageDom, el: NodeId) -> bool {
    page.dom.borrow().is_connected(el).unwrap_or(false)
        && crate::secure_context::secure_page(page)
        && invalid_reason(page, el).is_empty()
}

/// What a look at `el` sees now.
fn look(page: &PageDom, el: NodeId) -> Seen {
    let reason = invalid_reason(page, el);
    let rect = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        layout.bounding_client_rect(&dom, el)
    };
    let quarter = |v: f64| (v * 4.0).round() as i64;
    Seen { rect: [quarter(rect.x), quarter(rect.y), quarter(rect.width), quarter(rect.height)], reason }
}

/// Whether something other than `el` takes a hit at points spread over its box: a layer the
/// user could not see through that lies over it. (A hit test sees what takes pointer events: a
/// layer with `pointer-events: none` is not found, as Chrome's occlusion test, which asks the
/// compositor, would.)
fn occluded(page: &PageDom, el: NodeId) -> bool {
    let rect = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        layout.bounding_client_rect(&dom, el)
    };
    [(0.5, 0.5), (0.15, 0.15), (0.85, 0.15), (0.15, 0.85), (0.85, 0.85)]
        .into_iter()
        .any(|(fx, fy)| crate::layout_api::hit_test(page, rect.x + rect.width * fx, rect.y + rect.height * fy) != Some(el))
}

/// The rendering update looks at each permission element: a change of its box or of its validity
/// restarts the cooldown (it is not what the user saw a moment ago), and a change of validity
/// is `validationstatuschange`. One empty-map test for a page without permission elements.
pub(crate) fn observe(page: &Rc<PageDom>) {
    if page.is_disposed() || page.permission_elements.borrow().is_empty() {
        return;
    }
    let elements: Vec<NodeId> = page.permission_elements.borrow().keys().copied().collect();
    for el in elements {
        if !page.dom.borrow().is_connected(el).unwrap_or(false) {
            continue;
        }
        let now = look(page, el);
        let (restart, reason_changed) = {
            let mut map = page.permission_elements.borrow_mut();
            let Some(p) = map.get_mut(&el) else { continue };
            let before = p.seen.replace(now.clone());
            let restart = before.as_ref().is_some_and(|b| *b != now);
            if restart {
                p.attached = Instant::now();
            }
            (restart, before.as_ref().is_some_and(|b| b.reason != now.reason))
        };
        if restart && reason_changed {
            fire(page, el, "validationstatuschange");
        }
    }
}

// ----- IDL ---------------------------------------------------------------------------------

/// `setConstraints(constraints)`: the dictionary is kept for the click that asks for the stream.
pub(crate) fn set_constraints<'s>(page: &Rc<PageDom>, el: NodeId, s: &Scope<'s>, value: Value<'s>) {
    let mut map = page.permission_elements.borrow_mut();
    // (The entries of elements that are gone go first: a page that makes and drops elements
    // does not pile dictionaries up.)
    prune(page, &mut map);
    let p = map.entry(el).or_insert_with(|| Pepc::new());
    p.constraints = (!value.is_nullish()).then(|| Persistent::new(s, value));
}

/// `stream`/`track` (`which` 0) or `error` (1) of the element, `null` before there is one.
pub(crate) fn read<'s>(page: &PageDom, el: NodeId, s: &Scope<'s>, which: u8) -> Value<'s> {
    let map = page.permission_elements.borrow();
    let held = map.get(&el).and_then(|p| if which == 0 { p.result.as_ref() } else { p.error.as_ref() });
    held.map_or_else(|| s.null(), |v| v.get(s))
}

// ----- activation ---------------------------------------------------------------------------

fn fire(page: &Rc<PageDom>, el: NodeId, ty: &str) {
    crate::input::fire_simple(page, el, ty, false, false);
}

/// Records the outcome (`result`: the stream or track; `error`) and tells the page.
fn finish(page: &Rc<PageDom>, el: NodeId, ty: &str, result: Option<Persistent>, error: Option<Persistent>) {
    {
        let mut map = page.permission_elements.borrow_mut();
        let p = map.entry(el).or_insert_with(|| Pepc::new());
        p.result = result;
        p.error = error;
    }
    fire(page, el, ty);
}

fn fail(page: &Rc<PageDom>, s: &Scope<'_>, el: NodeId, ty: &str, error: JsError) {
    let value = error.to_value(s);
    finish(page, el, ty, None, Some(Persistent::new(s, value)));
}

/// The activation behavior of a permission element for the click `ev`, dispatched at `target`.
pub(crate) fn activate(page: &Rc<PageDom>, el: NodeId, ev: &EventData, target: NodeId) {
    let kind = kind_of(&page.dom.borrow(), el);
    let Some(kind) = kind else { return };
    let Some(realm) = page.main_world_realm().filter(|r| !r.is_disposed()) else { return };
    let Ok(s) = realm.scope() else { return };
    let (trusted, positionless) = {
        let state = ev.state.borrow();
        (state.is_trusted, ev.fields.borrow().pointer_id == -1)
    };
    if !trusted {
        // Only the user's click asks for a capability; a script's click, or a click event it
        // dispatches, is an error of the page.
        if matches!(kind, "usermedia" | "camera" | "microphone") {
            fail(
                page,
                &s,
                el,
                "error",
                JsError::dom("InvalidStateError", "The permission element was not activated by a user click."),
            );
        }
        return;
    }
    // The click must be on the element itself: a layer over it takes the click for itself.
    if target != el {
        return;
    }
    // What the user saw is what they get: no click counts that comes before the element has
    // looked the same for the cooldown, or while it is invalid, or in an insecure context.
    let now = look(page, el);
    let counts = {
        let mut map = page.permission_elements.borrow_mut();
        // (An element this has not seen before is new to it: its cooldown starts now.)
        let p = map.entry(el).or_insert_with(|| Pepc::new());
        let changed = p.seen.replace(now.clone()).is_some_and(|before| before != now);
        if changed {
            p.attached = Instant::now();
        }
        !changed && p.attached.elapsed() >= ATTACH_COOLDOWN
    };
    if !counts || !now.reason.is_empty() || !crate::secure_context::secure_page(page) {
        return;
    }
    // A pointer click needs the element to be what is under the pointer all over its box (a key
    // press has no pointer).
    if !positionless && occluded(page, el) {
        return;
    }
    match kind {
        "install" => install(page, el),
        // The position is `navigator.geolocation`'s to read; the element has no prompt to show
        // here, and nothing else a click could do (its `location` event is not made).
        "geolocation" => {}
        _ => capture(page, &s, el, kind),
    }
}

/// A click on `<usermedia>`, `<camera>` or `<microphone>`.
fn capture(page: &Rc<PageDom>, s: &Scope<'_>, el: NodeId, kind: &str) {
    // `getUserMedia` is `[SecureContext]` (`navigator.mediaDevices` is absent without one): so
    // is this request.
    if !crate::secure_context::secure(s, page) {
        return fail(page, s, el, "error", JsError::dom("NotAllowedError", "Capture needs a secure context."));
    }
    // The frame must be allowed the features (Permissions Policy: `camera`, `microphone`).
    // (In a frame it must have been handed to the frame by name: `allow="camera; microphone"`.)
    let allowed = permissions(kind).iter().all(|name| {
        crate::permissions_policy::check_feature(s, page, name) && crate::permissions_policy::feature_delegated(page, name)
    });
    if !allowed {
        return fail(page, s, el, "error", JsError::dom("NotAllowedError", "Permissions policy blocks the capture."));
    }
    // The user's decision is the context's setting; with none made there is nobody to ask.
    let granted = permissions(kind).iter().all(|name| permission_state(page, name) == PermissionSetting::Granted);
    if !granted {
        return fail(page, s, el, "cancel", JsError::dom("NotAllowedError", "Permission denied."));
    }
    let constraints = page.permission_elements.borrow().get(&el).and_then(|p| p.constraints.clone());
    let dictionary = constraints.map(|c| c.get(s)).filter(|v| v.is_object());
    let request = capture_request(s, kind, dictionary);
    let stream = request.and_then(|r| crate::media_stream::stream_helper(s, page, "getUserMedia", &[r]));
    match stream {
        Ok(stream) => {
            if kind == "usermedia" {
                finish(page, el, "stream", Some(Persistent::new(s, stream)), None);
            } else {
                let getter = if kind == "camera" { "getVideoTracks" } else { "getAudioTracks" };
                let track = stream
                    .as_object()
                    .and_then(|o| o.get_atom(getter).ok()?.as_object()?.call(Some(o), &[]).ok())
                    .and_then(|list| list.as_object()?.get_index(0).ok())
                    .filter(|t| t.is_object());
                match track {
                    Some(t) => finish(page, el, "track", Some(Persistent::new(s, t)), None),
                    None => fail(page, s, el, "error", JsError::dom("NotFoundError", "Requested device not found")),
                }
            }
        }
        Err(e) => fail(page, s, el, "error", e),
    }
}

const VIDEO_CONSTRAINT_KEYS: &[&str] = &[
    "width", "height", "aspectRatio", "frameRate", "facingMode", "resizeMode", "deviceId", "groupId",
    "whiteBalanceMode", "exposureMode", "focusMode", "exposureCompensation", "exposureTime",
    "colorTemperature", "iso", "brightness", "contrast", "saturation", "sharpness",
    "focusDistance", "pan", "tilt", "zoom", "torch",
];

const AUDIO_CONSTRAINT_KEYS: &[&str] = &[
    "sampleRate", "sampleSize", "echoCancellation", "autoGainControl", "noiseSuppression",
    "voiceIsolation", "latency", "channelCount", "deviceId", "groupId",
];

/// Sanitizes a `MediaTrackConstraintSet` dictionary to scalar values only (no `{exact}`/`{ideal}`/`advanced`
/// ranges, and only keys matching the track kind).
fn sanitize_constraints<'s>(
    s: &Scope<'s>,
    dict: pyro_js::Object<'s>,
    allowed: &[&'static str],
) -> Result<Value<'s>, JsError> {
    let out = s.object();
    for &key in allowed {
        let v = dict.get_atom(key)?;
        if v.is_number() || v.is_boolean() || v.is_string() {
            out.set_atom(key, v)?;
        }
    }
    Ok(out.value())
}

/// The `getUserMedia` constraints of a click on a `<usermedia>`, `<camera>` or `<microphone>`: a
/// `<usermedia>` asks for both unless its constraints leave one out (then the missing one is a
/// plain request), a `<camera>` or `<microphone>` for one track, constrained by its dictionary.
fn capture_request<'s>(s: &Scope<'s>, kind: &str, dictionary: Option<Value<'s>>) -> Result<Value<'s>, JsError> {
    let request = s.object();
    match kind {
        "camera" => {
            let v = match dictionary.and_then(|d| d.as_object()) {
                Some(d) => sanitize_constraints(s, d, VIDEO_CONSTRAINT_KEYS)?,
                None => s.boolean(true),
            };
            request.set_atom("video", v)?;
        }
        "microphone" => {
            let v = match dictionary.and_then(|d| d.as_object()) {
                Some(d) => sanitize_constraints(s, d, AUDIO_CONSTRAINT_KEYS)?,
                None => s.boolean(true),
            };
            request.set_atom("audio", v)?;
        }
        _ => {
            for (name, keys) in [("video", VIDEO_CONSTRAINT_KEYS), ("audio", AUDIO_CONSTRAINT_KEYS)] {
                let given = match dictionary.and_then(|d| d.as_object()) {
                    Some(d) => d.get_atom(name)?,
                    None => s.undefined(),
                };
                let sanitized = if given.is_undefined() || given.is_null() {
                    s.boolean(true)
                } else if given.is_boolean() {
                    given
                } else if let Some(obj) = given.as_object() {
                    sanitize_constraints(s, obj, keys)?
                } else {
                    s.boolean(true)
                };
                request.set_atom(name, sanitized)?;
            }
        }
    }
    Ok(request.value())
}

/// A click on `<install>`: the `manifest` and `manifestid` it names must be usable
/// (`invalid-data` otherwise). Installing needs a prompt that a headless browser has not, so a
/// valid request ends as `aborted`, as when the user dismisses it.
fn install(page: &Rc<PageDom>, el: NodeId) {
    let result = {
        let dom = page.dom.borrow();
        let attr = |name: &str| {
            dom.get_attribute(el, name).ok().flatten().map(|v| v.trim_matches(|c: char| c.is_ascii_whitespace()).to_owned())
        };
        let base = url::Url::parse(&page.document_url()).ok();
        let resolve = |value: &str, against: Option<&url::Url>| -> Option<url::Url> {
            match against {
                Some(b) => b.join(value).ok(),
                None => url::Url::parse(value).ok(),
            }
        };
        // `None`: no manifest, `Some(None)`: one that is empty or no URL.
        let manifest: Option<Option<url::Url>> =
            attr("manifest").map(|m| if m.is_empty() { None } else { resolve(&m, base.as_ref()) });
        let id = attr("manifestid");
        let valid = match (&manifest, &id) {
            (Some(None), _) => false,
            // An identity without a manifest to belong to.
            (None, Some(_)) => false,
            (Some(Some(m)), Some(id)) => !id.is_empty() && resolve(id, Some(m)).is_some(),
            _ => true,
        };
        if valid {
            "aborted"
        } else {
            "invalid-data"
        }
    };
    let ev = EventCore::trusted(page, EventInterface::InstallResultEvent, "installresult", false, false);
    ev.fields.borrow_mut().install_result = result;
    let key = page.dom.borrow().node_key(el);
    if let Some(key) = key {
        crate::target::fire(page, key, &ev);
    }
}
