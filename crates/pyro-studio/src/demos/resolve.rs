//! Focus tags that survive code changes. A focus target stores *which* element, not where:
//!
//! 1. **key**: a stable CSS key (`[data-pyro-src="..."]`, `[data-testid="..."]` or `#id`);
//! 2. **source**: the component source `file:line` the inspector reads (React in a dev build, or a
//!    plain page's own markup), checked on the best few candidates when the key is gone;
//! 3. **role + name**: the accessible locator;
//! 4. **fuzzy**: the same role (else tag) whose name or text is like the last one and which sits
//!    near where it was;
//! 5. **text**: the deepest element containing the last text.
//!
//! [`resolve_step`] finds the targets of a step in the page as it is now and returns boxes in CSS
//! px of the viewport (and, with the frame's scale, in device pixels: their union is the region the
//! video zooms to). Each target reports what happened: `same`, `moved`, `renamed` (the name or
//! text differs now) or `lost`, and how it was found, so an editor can say "renamed (matched by
//! fallback)" and offer to re-tag. [`tag_from_selection`] builds a target from a canvas selection.

use serde::Deserialize;
use serde_json::Value;

use super::model::{DemoStep, FocusTarget};
use crate::flows::record::PageIo;

/// Reads the component source of the element at `path` (child indexes from the document element)
/// as `file:line`, when the build can tell. The inspector does this for real frames.
pub trait SourceProbe: Send + Sync {
    fn source_of(&self, path: &[u32]) -> Option<String>;
}

/// A box in CSS px: `[x, y, width, height]`.
pub type CssBox = [f64; 4];

/// How far a box may differ from where it was before it counts as moved, CSS px.
pub const MOVE_TOLERANCE: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Same,
    Moved,
    Renamed,
    Lost,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Same => "same",
            Outcome::Moved => "moved",
            Outcome::Renamed => "renamed",
            Outcome::Lost => "lost",
        }
    }
}

/// What resolving one target came to.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetResolution {
    /// Index in the step's `focus`.
    pub index: usize,
    pub outcome: Outcome,
    /// How it was found: `key`, `source`, `role-name`, `fuzzy`, `text` (empty when lost).
    pub via: String,
    /// "renamed (matched by fallback): \"Add\" to \"Add panda\"".
    pub detail: String,
    pub box_css: Option<CssBox>,
    pub box_device: Option<[i64; 4]>,
    /// The target as it should be stored now (new name, text, box, key): what "accept" writes.
    pub updated: Option<FocusTarget>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepResolution {
    pub targets: Vec<TargetResolution>,
    /// The boxes of the targets found, CSS px.
    pub boxes_css: Vec<CssBox>,
    /// The union of the boxes in device pixels `[left, top, right, bottom]`; `None` without focus.
    pub region_device: Option<[i64; 4]>,
}

impl StepResolution {
    /// Targets that are not simply where they were: moved, renamed or lost.
    pub fn problems(&self) -> Vec<&TargetResolution> {
        self.targets.iter().filter(|t| t.outcome != Outcome::Same).collect()
    }

    pub fn lost(&self) -> bool {
        self.targets.iter().any(|t| t.outcome == Outcome::Lost)
    }
}

const COMMON_JS: &str = r#"
const norm = (s) => String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
const lc = (s) => norm(s).toLowerCase();
const visible = (el) => {
  if (!el || !el.getBoundingClientRect) return false;
  const r = el.getBoundingClientRect();
  if (!(r.width > 0 || r.height > 0)) return false;
  const cs = getComputedStyle(el);
  return cs.visibility !== 'hidden' && cs.display !== 'none';
};
const textOf = (el) => norm(el.textContent);
const own = (el) => norm(Array.from(el.childNodes).filter((n) => n.nodeType === 3).map((n) => n.nodeValue).join(' ')) || textOf(el);
const labelOf = (el) => {
  const parts = [];
  if (el.id) { for (const l of document.querySelectorAll('label')) if (l.htmlFor === el.id) parts.push(textOf(l)); }
  if (!parts.length) { const l = el.closest && el.closest('label'); if (l) parts.push(textOf(l)); }
  return norm(parts.join(' '));
};
const roleOf = (el) => {
  const ex = el.getAttribute && el.getAttribute('role');
  if (ex) return ex.split(/\s+/)[0];
  const t = el.tagName.toLowerCase();
  if (t === 'button' || t === 'summary') return 'button';
  if (t === 'a') return el.hasAttribute('href') ? 'link' : '';
  if (t === 'input') {
    const ty = (el.getAttribute('type') || 'text').toLowerCase();
    if (ty === 'checkbox') return 'checkbox';
    if (ty === 'radio') return 'radio';
    if (ty === 'button' || ty === 'submit' || ty === 'reset' || ty === 'image') return 'button';
    if (ty === 'range') return 'slider';
    if (ty === 'number') return 'spinbutton';
    if (ty === 'search') return 'searchbox';
    if (ty === 'hidden' || ty === 'password' || ty === 'file') return '';
    return 'textbox';
  }
  if (t === 'textarea') return 'textbox';
  if (t === 'select') return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
  if (/^h[1-6]$/.test(t)) return 'heading';
  if (t === 'img') return el.getAttribute('alt') === '' ? 'presentation' : 'img';
  return ({ ul: 'list', ol: 'list', li: 'listitem', nav: 'navigation', main: 'main', dialog: 'dialog', table: 'table', option: 'option' })[t] || '';
};
const nameOf = (el) => {
  const a = el.getAttribute('aria-label');
  if (a && norm(a)) return norm(a);
  const lb = el.getAttribute('aria-labelledby');
  if (lb) { const t = norm(lb.split(/\s+/).map((i) => document.getElementById(i)).filter(Boolean).map(textOf).join(' ')); if (t) return t; }
  const t = el.tagName.toLowerCase();
  if (t === 'input') {
    const ty = (el.getAttribute('type') || 'text').toLowerCase();
    if (ty === 'submit' || ty === 'button' || ty === 'reset') return norm(el.value || (ty === 'submit' ? 'Submit' : ty === 'reset' ? 'Reset' : ''));
    if (ty === 'image') return norm(el.getAttribute('alt'));
  }
  if (t === 'input' || t === 'select' || t === 'textarea') return labelOf(el) || norm(el.getAttribute('placeholder') || el.getAttribute('title'));
  if (t === 'img') return norm(el.getAttribute('alt') || el.getAttribute('title'));
  const r = roleOf(el);
  if (r === 'button' || r === 'link' || r === 'heading' || r === 'option' || r === 'tab' || r === 'menuitem' || r === 'listitem' || r === 'dialog') return textOf(el) || norm(el.getAttribute('title'));
  return norm(el.getAttribute('title'));
};
const pathOf = (el) => {
  const p = []; let e = el;
  while (e && e !== document.documentElement) { const par = e.parentElement; if (!par) return null; p.unshift(Array.prototype.indexOf.call(par.children, e)); e = par; }
  return p;
};
const boxOf = (el) => { const r = el.getBoundingClientRect(); return [r.x, r.y, r.width, r.height]; };
const info = (el, how, score) => ({ how, score, path: pathOf(el), box: boxOf(el), role: roleOf(el), name: nameOf(el), text: own(el).slice(0, 120), tag: el.tagName.toLowerCase(), src: el.getAttribute('data-pyro-src') || '' });
"#;

/// The script that finds `targets` (an array of focus targets as JSON) and answers an array, one
/// entry per target: `{ found: Info | null, cands: [Info] }`.
pub fn resolve_script(targets: &Value) -> String {
    format!(
        r#"(function (targets) {{ {COMMON_JS}
const all = Array.from(document.querySelectorAll('body *')).filter(visible);
const words = (s) => new Set(lc(s).split(/[^\p{{L}}\p{{N}}]+/u).filter(Boolean));
const sim = (a, b) => {{ const x = words(a), y = words(b); if (!x.size && !y.size) return 1; if (!x.size || !y.size) return 0; let i = 0; for (const w of x) if (y.has(w)) i++; return i / (x.size + y.size - i); }};
const dist = (a, b) => Math.hypot(a[0] + a[2] / 2 - b[0] - b[2] / 2, a[1] + a[3] / 2 - b[1] - b[3] / 2);
const prox = (a, b) => b ? Math.max(0, 1 - dist(a, b) / (Math.max(b[2], b[3], 40) * 4)) : 0;
return JSON.stringify(targets.map((t) => {{
  let hits = [];
  if (t.key) {{ try {{ hits = Array.from(document.querySelectorAll(t.key)).filter(visible); }} catch (e) {{}} }}
  if (hits.length) {{
    if (t.box) hits.sort((a, b) => dist(boxOf(a), t.box) - dist(boxOf(b), t.box));
    return {{ found: info(hits[0], 'key', 1), cands: [] }};
  }}
  const withRole = t.role ? all.filter((el) => roleOf(el) === t.role) : [];
  const exact = t.role && t.name ? withRole.filter((el) => lc(nameOf(el)) === lc(t.name)) : [];
  if (exact.length) {{
    if (t.box) exact.sort((a, b) => dist(boxOf(a), t.box) - dist(boxOf(b), t.box));
    return {{ found: info(exact[0], 'role-name', 1), cands: exact.slice(0, 6).map((e) => info(e, 'role-name', 1)) }};
  }}
  const pool = t.role ? withRole : (t.tag ? all.filter((el) => el.tagName.toLowerCase() === t.tag) : []);
  const scored = pool.map((el) => {{
    const ts = Math.max(sim(nameOf(el), t.name || ''), sim(own(el), t.text || ''), sim(nameOf(el), t.text || ''), sim(own(el), t.name || ''));
    return {{ el, score: 0.65 * ts + 0.35 * prox(boxOf(el), t.box) }};
  }}).sort((a, b) => b.score - a.score);
  const cands = scored.slice(0, 6).map((s) => info(s.el, 'fuzzy', s.score));
  if (scored.length && scored[0].score >= 0.35) return {{ found: cands[0], cands }};
  const needle = lc(t.text || t.name || '');
  if (needle) {{
    const hs = all.filter((el) => lc(own(el)).includes(needle));
    const deep = hs.filter((el) => !hs.some((o) => o !== el && el.contains(o)));
    if (deep.length) {{ if (t.box) deep.sort((a, b) => dist(boxOf(a), t.box) - dist(boxOf(b), t.box)); return {{ found: info(deep[0], 'text', 0.3), cands }}; }}
  }}
  return {{ found: null, cands }};
}}));
}})({})"#,
        targets
    )
}

#[derive(Deserialize, Clone, Debug)]
struct Info {
    how: String,
    #[serde(default)]
    score: f64,
    path: Option<Vec<u32>>,
    #[serde(rename = "box")]
    bx: CssBox,
    role: String,
    name: String,
    text: String,
    tag: String,
    #[serde(default)]
    src: String,
}

#[derive(Deserialize, Debug)]
struct Answer {
    found: Option<Info>,
    #[serde(default)]
    cands: Vec<Info>,
}

fn as_json(v: Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::Null),
        other => other,
    }
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn moved(a: CssBox, b: CssBox) -> bool {
    a.iter().zip(b.iter()).any(|(x, y)| (x - y).abs() > MOVE_TOLERANCE)
}

pub fn device_box(b: CssBox, scale: f64) -> [i64; 4] {
    [(b[0] * scale).floor() as i64, (b[1] * scale).floor() as i64, ((b[0] + b[2]) * scale).ceil() as i64, ((b[1] + b[3]) * scale).ceil() as i64]
}

/// The union of boxes (CSS px, `[x, y, w, h]`) padded by `pad_css`, in device pixels
/// `[left, top, right, bottom]`, clamped to an `image_w` x `image_h` picture.
pub fn region_of(boxes: &[CssBox], scale: f64, pad_css: f64, image_w: u32, image_h: u32) -> Option<[i64; 4]> {
    let first = boxes.first()?;
    let mut u = device_box(*first, scale);
    for b in &boxes[1..] {
        let d = device_box(*b, scale);
        u = [u[0].min(d[0]), u[1].min(d[1]), u[2].max(d[2]), u[3].max(d[3])];
    }
    let pad = (pad_css * scale).round() as i64;
    let r = [(u[0] - pad).max(0), (u[1] - pad).max(0), (u[2] + pad).min(i64::from(image_w)), (u[3] + pad).min(i64::from(image_h))];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

fn target_json(t: &FocusTarget) -> Value {
    serde_json::json!({ "key": t.key, "role": t.role, "name": t.name, "text": t.text, "tag": t.tag, "box": t.last_box })
}

fn updated(old: &FocusTarget, f: &Info, src: &str) -> FocusTarget {
    FocusTarget {
        src: if src.is_empty() { old.src.clone() } else { src.to_owned() },
        key: old.key.clone(),
        role: if f.role.is_empty() { old.role.clone() } else { f.role.clone() },
        name: f.name.clone(),
        text: f.text.clone(),
        tag: f.tag.clone(),
        last_box: Some(f.bx),
    }
}

/// Finds the focus targets of `step` in the page as it is now. `probe` (the inspector) lets a
/// target that has lost its key be recognised by its component source; `scale` turns boxes into
/// device pixels. A target the page cannot be asked about is `lost`.
pub fn resolve_step(io: &dyn PageIo, probe: Option<&dyn SourceProbe>, step: &DemoStep, scale: f64) -> StepResolution {
    resolve_targets(io, probe, &step.focus, scale)
}

pub fn resolve_targets(io: &dyn PageIo, probe: Option<&dyn SourceProbe>, focus: &[FocusTarget], scale: f64) -> StepResolution {
    let mut out = StepResolution::default();
    if focus.is_empty() {
        return out;
    }
    let script = resolve_script(&Value::Array(focus.iter().map(target_json).collect()));
    let answers: Vec<Answer> = io.eval(&script).ok().map(as_json).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    for (i, t) in focus.iter().enumerate() {
        let lost = |detail: String| TargetResolution { index: i, outcome: Outcome::Lost, via: String::new(), detail, box_css: None, box_device: None, updated: None };
        let Some(a) = answers.get(i) else {
            out.targets.push(lost("the page could not be asked".into()));
            continue;
        };
        let mut found = a.found.clone();
        let mut via = found.as_ref().map(|f| f.how.clone()).unwrap_or_default();
        let mut src_now = found.as_ref().map(|f| f.src.clone()).unwrap_or_default();
        // The key is gone: a candidate whose component source is the recorded one is the element.
        if via != "key" && !t.src.is_empty() {
            if let Some(p) = probe {
                let want = t.src.clone();
                let hit = a.cands.iter().chain(found.iter()).find(|c| c.path.as_deref().and_then(|path| p.source_of(path)).as_deref() == Some(want.as_str())).cloned();
                if let Some(h) = hit {
                    found = Some(h);
                    via = "source".into();
                    src_now = want;
                } else if let Some(f) = &found {
                    if let Some(now) = f.path.as_deref().and_then(|path| p.source_of(path)) {
                        src_now = now;
                    }
                }
            }
        }
        let Some(f) = found else {
            out.targets.push(lost(format!("lost: nothing on the page matches {}", describe(t))));
            continue;
        };
        let rec = if !t.name.is_empty() { (&t.name, &f.name) } else { (&t.text, &f.text) };
        let renamed = !rec.0.is_empty() && norm(rec.0) != norm(rec.1);
        let how = match via.as_str() {
            "key" => "matched by tag",
            "source" => "matched by source",
            _ => "matched by fallback",
        };
        let was = t.last_box;
        let did_move = was.is_some_and(|w| moved(w, f.bx));
        let (outcome, detail) = if renamed {
            (Outcome::Renamed, format!("renamed ({how}): {:?} to {:?}", rec.0, rec.1))
        } else if did_move {
            (Outcome::Moved, format!("moved ({how}): from {} to {}", fmt_box(was.unwrap()), fmt_box(f.bx)))
        } else if via != "key" && !t.key.is_empty() {
            (Outcome::Same, format!("same ({how}): the tag {} is gone, found again", t.key))
        } else {
            (Outcome::Same, "same".to_owned())
        };
        let mut upd = updated(t, &f, &src_now);
        if !f.src.is_empty() && t.key.is_empty() {
            upd.key = format!("[data-pyro-src=\"{}\"]", f.src);
        }
        out.boxes_css.push(f.bx);
        out.targets.push(TargetResolution { index: i, outcome, via, detail, box_css: Some(f.bx), box_device: Some(device_box(f.bx, scale)), updated: Some(upd) });
        let _ = f.score;
        let _ = &f.tag;
    }
    if !out.boxes_css.is_empty() {
        // The union, unpadded and unclamped: the exporter clamps to its picture.
        out.region_device = region_of(&out.boxes_css, scale, 0.0, u32::MAX, u32::MAX);
    }
    out
}

fn fmt_box(b: CssBox) -> String {
    format!("[{:.0}, {:.0}, {:.0}, {:.0}]", b[0], b[1], b[2], b[3])
}

fn describe(t: &FocusTarget) -> String {
    let mut p = Vec::new();
    if !t.key.is_empty() {
        p.push(t.key.clone());
    }
    if !t.role.is_empty() {
        p.push(format!("{} {:?}", t.role, t.name));
    } else if !t.text.is_empty() {
        p.push(format!("{:?}", t.text));
    }
    if !t.src.is_empty() {
        p.push(format!("at {}", t.src));
    }
    p.join(", ")
}

/// Builds a focus target from the element `path` names in the frame (a canvas selection): its
/// stable key, accessible locator, text, tag and box; `probe` adds the component source.
pub fn tag_from_selection(io: &dyn PageIo, probe: Option<&dyn SourceProbe>, path: &[u32]) -> Result<FocusTarget, String> {
    let script = format!(
        r#"(function (p) {{ {COMMON_JS}
let el = document.documentElement; for (const i of p) el = el && el.children[i];
if (!el) return null;
const q = (s) => String(s).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
let key = '';
const ps = el.getAttribute('data-pyro-src'), tid = el.getAttribute('data-testid');
const one = (css) => {{ try {{ return document.querySelectorAll(css).length === 1; }} catch (e) {{ return false; }} }};
if (ps && one('[data-pyro-src="' + q(ps) + '"]')) key = '[data-pyro-src="' + q(ps) + '"]';
else if (tid && one('[data-testid="' + q(tid) + '"]')) key = '[data-testid="' + q(tid) + '"]';
else if (el.id && one('#' + CSS.escape(el.id))) key = '#' + CSS.escape(el.id);
const i = info(el, 'key', 1);
return JSON.stringify({{ key, role: i.role, name: i.name, text: i.text, tag: i.tag, box: i.box, src: i.src }});
}})({})"#,
        serde_json::to_string(path).map_err(|e| e.to_string())?
    );
    let v = as_json(io.eval(&script)?);
    if v.is_null() {
        return Err("the element is not in this frame".into());
    }
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let bx = v.get("box").and_then(Value::as_array).filter(|a| a.len() == 4).map(|a| [a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0), a[3].as_f64().unwrap_or(0.0)]);
    let mut t = FocusTarget { src: probe.and_then(|p| p.source_of(path)).unwrap_or_default(), key: s("key"), role: s("role"), name: s("name"), text: s("text"), tag: s("tag"), last_box: bx };
    if t.src.is_empty() {
        t.src = s("src");
    }
    // A text-only element (a paragraph) is found by its text; keep the name equal to it for the comparison.
    if t.name.is_empty() && t.role.is_empty() && t.key.is_empty() && t.text.is_empty() && t.src.is_empty() {
        return Err("nothing identifies this element (no id, role, name or text): select a more specific one".into());
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn regions_are_the_padded_union_in_device_pixels() {
        let r = region_of(&[[10.0, 20.0, 30.0, 10.0], [100.0, 50.0, 20.0, 20.0]], 2.0, 16.0, 2880, 1800).unwrap();
        // union css [10,20]..[120,70] -> device [20,40]..[240,140]; pad 32.
        assert_eq!(r, [0, 8, 272, 172]);
        // Clamped to the picture.
        let r = region_of(&[[0.0, 0.0, 2000.0, 2000.0]], 1.0, 16.0, 500, 400).unwrap();
        assert_eq!(r, [0, 0, 500, 400]);
        assert!(region_of(&[], 1.0, 0.0, 10, 10).is_none());
        assert_eq!(device_box([1.2, 2.2, 3.0, 4.0], 2.0), [2, 4, 9, 13]);
    }

    /// A page that answers the resolve script with canned answers, to test the classification.
    struct Canned(Mutex<String>);
    impl PageIo for Canned {
        fn eval(&self, _: &str) -> Result<Value, String> {
            Ok(Value::String(self.0.lock().unwrap().clone()))
        }
        fn mouse(&self, _: crate::engine::Mouse, _: f64, _: f64, _: f64, _: f64) -> Result<(), String> {
            Ok(())
        }
        fn text(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn key(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn info(how: &str, name: &str, bx: CssBox, src: &str, path: Vec<u32>) -> Value {
        serde_json::json!({ "how": how, "score": 1.0, "path": path, "box": bx, "role": "button", "name": name, "text": name, "tag": "button", "src": src })
    }

    fn tag() -> FocusTarget {
        FocusTarget { key: "#add".into(), role: "button".into(), name: "Add".into(), text: "Add".into(), tag: "button".into(), last_box: Some([16.0, 80.0, 60.0, 34.0]), ..FocusTarget::default() }
    }

    fn run(answer: Value, t: FocusTarget, probe: Option<&dyn SourceProbe>) -> TargetResolution {
        let io = Canned(Mutex::new(serde_json::to_string(&Value::Array(vec![answer])).unwrap()));
        resolve_targets(&io, probe, &[t], 2.0).targets.remove(0)
    }

    #[test]
    fn outcomes_same_moved_renamed_lost() {
        let same = run(serde_json::json!({ "found": info("key", "Add", [16.0, 80.0, 60.0, 34.0], "", vec![1]), "cands": [] }), tag(), None);
        assert_eq!((same.outcome, same.detail.as_str()), (Outcome::Same, "same"));
        assert_eq!(same.box_device, Some([32, 160, 152, 228]));

        let moved = run(serde_json::json!({ "found": info("key", "Add", [16.0, 120.0, 60.0, 34.0], "", vec![1]), "cands": [] }), tag(), None);
        assert_eq!(moved.outcome, Outcome::Moved);
        assert!(moved.detail.starts_with("moved (matched by tag)"), "{}", moved.detail);

        // Within the tolerance it did not move.
        let near = run(serde_json::json!({ "found": info("key", "Add", [17.0, 81.0, 60.0, 34.0], "", vec![1]), "cands": [] }), tag(), None);
        assert_eq!(near.outcome, Outcome::Same);

        let renamed = run(serde_json::json!({ "found": info("fuzzy", "Add panda", [16.0, 80.0, 90.0, 34.0], "", vec![1]), "cands": [] }), tag(), None);
        assert_eq!(renamed.outcome, Outcome::Renamed);
        assert_eq!(renamed.detail, "renamed (matched by fallback): \"Add\" to \"Add panda\"");
        assert_eq!(renamed.updated.as_ref().unwrap().name, "Add panda");

        let by_key = run(serde_json::json!({ "found": info("key", "Create", [16.0, 80.0, 60.0, 34.0], "", vec![1]), "cands": [] }), tag(), None);
        assert_eq!(by_key.detail, "renamed (matched by tag): \"Add\" to \"Create\"");

        let found_again = run(serde_json::json!({ "found": info("role-name", "Add", [16.0, 80.0, 60.0, 34.0], "", vec![1]), "cands": [] }), tag(), None);
        assert_eq!(found_again.outcome, Outcome::Same);
        assert!(found_again.detail.contains("found again"), "{}", found_again.detail);

        let lost = run(serde_json::json!({ "found": null, "cands": [] }), tag(), None);
        assert_eq!(lost.outcome, Outcome::Lost);
        assert!(lost.detail.starts_with("lost:"), "{}", lost.detail);
        assert!(lost.box_css.is_none());
    }

    #[test]
    fn the_component_source_picks_among_candidates() {
        struct P;
        impl SourceProbe for P {
            fn source_of(&self, path: &[u32]) -> Option<String> {
                Some(format!("src/Panel.tsx:{}", 40 + path[0]))
            }
        }
        let mut t = tag();
        t.key = String::new();
        t.src = "src/Panel.tsx:42".into();
        // Two candidates; the second's source is the recorded one, though the fuzzy pick was the first.
        let a = serde_json::json!({
            "found": info("fuzzy", "Add item", [10.0, 10.0, 60.0, 34.0], "", vec![1]),
            "cands": [info("fuzzy", "Add item", [10.0, 10.0, 60.0, 34.0], "", vec![1]), info("fuzzy", "Add panda", [16.0, 80.0, 60.0, 34.0], "", vec![2])]
        });
        let r = run(a, t, Some(&P));
        assert_eq!(r.via, "source");
        assert_eq!(r.box_css, Some([16.0, 80.0, 60.0, 34.0]));
        assert_eq!(r.outcome, Outcome::Renamed);
        assert!(r.detail.contains("matched by source"), "{}", r.detail);
        assert_eq!(r.updated.unwrap().src, "src/Panel.tsx:42");
    }

    #[test]
    fn the_resolve_script_is_a_complete_expression() {
        let s = resolve_script(&serde_json::json!([{ "key": "#a\"b", "role": "button" }]));
        assert!(s.starts_with("(function (targets)") && s.ends_with(r##"[{"key":"#a\"b","role":"button"}])"##), "{}", &s[s.len() - 60..]);
    }
}
