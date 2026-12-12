//! Record steps from the canvas. While a frame is in Interact mode, the shell hands each input
//! it forwards to the page (mouse down and up, text, keys) to a [`Recorder`] **before**
//! forwarding it; the recorder asks the page what the input hit and turns it into semantic
//! [`Step`]s: a click on "Add" becomes `click role=button name="Add"`, typing in a field becomes
//! one `fill` with the field's final value, a click on a checkbox becomes `check` or `uncheck`,
//! Enter becomes `press Enter` at the focused field. After an input that made the page request
//! something, or navigate, a `wait` until the page is quiet follows.
//!
//! Locators are chosen in the page (see `script`): the first of role + accessible name, label,
//! placeholder, visible text, test id, css that names exactly one visible element. Pyro has no
//! codegen of its own to reuse (Playwright's recorder is not in the repository; the SDK's
//! `getByRole` only resolves locators), so the same priority is implemented in `script::LIB`.
//!
//! Not recorded: pointer moves (no hover steps), drags, and wheel events (the State model has no
//! scroll step yet), clicks that only focus a text field (the `fill` that follows covers them).
//!
//! "Save as State" ([`Recorder::save_as_state`]) turns the recording into a derived State of the
//! frame's State, whose `steps` replay it when the State is built.

use std::sync::Arc;

use serde_json::Value;

use super::script::{call, target_from};
use crate::engine::Mouse;
use crate::states::model::{Step, Target};
use crate::states::{LiveFrame, StatesCore};

/// What the recorder and the player need of a page.
pub trait PageIo: Send + Sync {
    /// Evaluates `expression` for its value (read only: not an interaction).
    fn eval(&self, expression: &str) -> Result<Value, String>;
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String>;
    fn text(&self, text: &str) -> Result<(), String>;
    fn key(&self, key: &str) -> Result<(), String>;
}

impl PageIo for LiveFrame {
    fn eval(&self, expression: &str) -> Result<Value, String> {
        let text = self.query_json_now(expression)?;
        if text == "undefined" {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| format!("the page answered something unreadable: {e}"))
    }
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        LiveFrame::mouse(self, kind, x, y, dx, dy)
    }
    fn text(&self, text: &str) -> Result<(), String> {
        LiveFrame::text(self, text)
    }
    fn key(&self, key: &str) -> Result<(), String> {
        LiveFrame::key(self, key)
    }
}

/// Asks the page `F.<expr>` through the library; the JSON it answered (null when it failed).
pub fn ask(io: &dyn PageIo, expr: &str) -> Value {
    match io.eval(&call(expr)) {
        Ok(Value::String(s)) => serde_json::from_str(&s).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// One recorded step and what the page did right after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Recorded {
    pub step: Step,
    /// The page's route after the step, when it changed (a single-page app's navigation).
    pub route_after: Option<String>,
    /// The document was replaced (a full page load).
    pub navigated: bool,
}

struct Down {
    x: f64,
    y: f64,
    info: Value,
}

struct Pending {
    target: Option<Target>,
    typed: String,
}

pub struct Recorder {
    steps: Vec<Recorded>,
    down: Option<Down>,
    pending: Option<Pending>,
    last: Option<(u64, String)>,
    started: bool,
}

impl Default for Recorder {
    fn default() -> Self {
        Recorder::new()
    }
}

fn is_text_key(key: &str) -> bool {
    key.chars().count() == 1 && !key.chars().next().is_some_and(char::is_control)
}

impl Recorder {
    pub fn new() -> Recorder {
        Recorder { steps: Vec::new(), down: None, pending: None, last: None, started: false }
    }

    /// Starts watching the page (installs the request counter). Done on the first input if not.
    pub fn start(&mut self, io: &dyn PageIo) {
        let st = ask(io, "state()");
        self.last = Some((st["requests"].as_u64().unwrap_or(0), st["href"].as_str().unwrap_or("").to_owned()));
        self.started = true;
    }

    /// The steps so far (an unfinished `fill` is not in them: see [`Recorder::finish`]).
    pub fn recorded(&self) -> &[Recorded] {
        &self.steps
    }

    pub fn steps(&self) -> Vec<Step> {
        self.steps.iter().map(|r| r.step.clone()).collect()
    }

    pub fn clear(&mut self) {
        self.steps.clear();
        self.down = None;
        self.pending = None;
    }

    fn push(&mut self, step: Step) {
        self.steps.push(Recorded { step, route_after: None, navigated: false });
    }

    /// What the last step caused: requests (a `wait` until quiet follows), a new route, a new document.
    fn settle(&mut self, io: &dyn PageIo) {
        let Some((requests, href)) = self.last.clone() else { return };
        let st = ask(io, "state()");
        if st.is_null() {
            return;
        }
        let (now_requests, now_href) = (st["requests"].as_u64().unwrap_or(0), st["href"].as_str().unwrap_or("").to_owned());
        let fresh = st["fresh"].as_bool().unwrap_or(false);
        let Some(last) = self.steps.last_mut() else {
            self.last = Some((now_requests, now_href));
            return;
        };
        if now_href != href {
            last.route_after = Some(now_href.clone());
        }
        if fresh {
            last.navigated = true;
        }
        let caused = fresh || now_requests > requests || now_href != href;
        self.last = Some((now_requests, now_href));
        let idle_already = matches!(self.steps.last(), Some(Recorded { step: Step::Wait { target: None, ms: None }, .. }));
        if caused && !idle_already && !matches!(self.steps.last().map(|r| &r.step), Some(Step::Wait { .. })) {
            self.push(Step::Wait { target: None, ms: None });
        }
    }

    fn flush_fill(&mut self, io: &dyn PageIo) {
        let Some(p) = self.pending.take() else { return };
        let value = ask(io, "activeValue()").as_str().map(str::to_owned).unwrap_or(p.typed.clone());
        match p.target {
            Some(target) => self.push(Step::Fill { target, value }),
            None => self.push(Step::Type { text: p.typed }),
        }
    }

    /// Call with each pointer event **before** forwarding it to the page.
    pub fn mouse(&mut self, io: &dyn PageIo, kind: Mouse, x: f64, y: f64) {
        if !self.started {
            self.start(io);
        }
        match kind {
            Mouse::Down => {
                self.settle(io);
                self.flush_fill(io);
                let info = ask(io, &format!("at({x}, {y})"));
                self.down = Some(Down { x, y, info });
            }
            Mouse::Up => {
                let Some(d) = self.down.take() else { return };
                if (d.x - x).hypot(d.y - y) > 6.0 || d.info.is_null() {
                    return;
                }
                let target = target_from(&d.info["target"]);
                let (ty, text_field) = (d.info["type"].as_str().unwrap_or(""), d.info["textField"].as_bool().unwrap_or(false));
                if text_field {
                    return;
                }
                match ty {
                    "checkbox" if d.info["checked"].as_bool() == Some(true) => self.push(Step::Uncheck { target }),
                    "checkbox" | "radio" => self.push(Step::Check { target }),
                    _ => self.push(Step::Click { target }),
                }
                self.last.get_or_insert((0, String::new()));
            }
            Mouse::Move | Mouse::Wheel => {}
        }
    }

    /// Call with typed text **before** forwarding it.
    pub fn text(&mut self, io: &dyn PageIo, text: &str) {
        if !self.started {
            self.start(io);
        }
        if self.pending.is_none() {
            self.settle(io);
            let active = ask(io, "active()");
            let editable = active.get("textField").and_then(Value::as_bool).unwrap_or(false);
            let target = editable.then(|| target_from(&active["target"]));
            self.pending = Some(Pending { target, typed: String::new() });
        }
        if let Some(p) = &mut self.pending {
            p.typed.push_str(text);
        }
    }

    /// Call with a key or chord **before** forwarding it.
    pub fn key(&mut self, io: &dyn PageIo, key: &str) {
        if !self.started {
            self.start(io);
        }
        if is_text_key(key) {
            self.text(io, key);
            return;
        }
        if key == "Backspace" && self.pending.is_some() {
            // The fill's value is read back from the field, which has the deletion in it.
            if let Some(p) = &mut self.pending {
                p.typed.pop();
            }
            return;
        }
        self.settle(io);
        self.flush_fill(io);
        let active = ask(io, "active()");
        let target = (!active.is_null()).then(|| target_from(&active["target"]));
        self.push(Step::Press { key: key.to_owned(), target });
    }

    /// Ends the recording: the pending `fill` becomes a step, the last step's effects are noted.
    pub fn finish(&mut self, io: &dyn PageIo) -> Vec<Recorded> {
        if !self.started {
            return Vec::new();
        }
        self.settle(io);
        self.flush_fill(io);
        self.settle(io);
        self.steps.clone()
    }

    /// "Save as State": a new State derived from `base` (the frame's State) whose steps are the
    /// recording, so the built State shows the page the recording ended on.
    pub fn save_as_state(&self, core: &Arc<StatesCore>, base: &str, name: &str) -> Result<crate::states::State, String> {
        if self.steps.is_empty() {
            return Err("nothing was recorded".into());
        }
        let mut s = core.create(name, Some(base)).map_err(|e| e.to_string())?;
        s.steps = self.steps();
        core.update(s).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A page that answers the library's calls from a script.
    struct Fake {
        at: Mutex<Value>,
        active: Mutex<Value>,
        value: Mutex<String>,
        requests: Mutex<u64>,
        href: Mutex<String>,
        fresh: Mutex<bool>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake { at: Mutex::new(Value::Null), active: Mutex::new(Value::Null), value: Mutex::new(String::new()), requests: Mutex::new(0), href: Mutex::new("/".into()), fresh: Mutex::new(false) }
        }
    }

    impl PageIo for Fake {
        fn eval(&self, e: &str) -> Result<Value, String> {
            let answer = if e.contains("F.state()") {
                let f = std::mem::take(&mut *self.fresh.lock().unwrap());
                serde_json::json!({ "fresh": f, "href": *self.href.lock().unwrap(), "requests": *self.requests.lock().unwrap(), "inflight": 0 })
            } else if e.contains("F.at(") {
                self.at.lock().unwrap().clone()
            } else if e.contains("F.activeValue()") {
                Value::String(self.value.lock().unwrap().clone())
            } else if e.contains("F.active()") {
                self.active.lock().unwrap().clone()
            } else {
                Value::Null
            };
            Ok(Value::String(answer.to_string()))
        }
        fn mouse(&self, _: Mouse, _: f64, _: f64, _: f64, _: f64) -> Result<(), String> {
            Ok(())
        }
        fn text(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn key(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn button(name: &str) -> Value {
        serde_json::json!({ "tag": "button", "role": "button", "name": name, "type": null, "checked": false, "textField": false, "target": { "role": "button", "name": name } })
    }

    fn field(label: &str) -> Value {
        serde_json::json!({ "tag": "input", "role": "textbox", "name": label, "type": "text", "checked": false, "textField": true, "target": { "label": label } })
    }

    fn click(r: &mut Recorder, io: &Fake, x: f64) {
        r.mouse(io, Mouse::Down, x, 10.0);
        r.mouse(io, Mouse::Up, x, 10.0);
    }

    #[test]
    fn clicks_typing_and_keys_become_semantic_steps() {
        let io = Fake::new();
        let mut r = Recorder::new();
        *io.at.lock().unwrap() = button("Add");
        click(&mut r, &io, 5.0);
        // Focus the field (a click on a text field records nothing), then type: one fill.
        *io.at.lock().unwrap() = field("Name");
        click(&mut r, &io, 50.0);
        *io.active.lock().unwrap() = field("Name");
        for c in ["B", "a", "m"] {
            r.text(&io, c);
        }
        r.key(&io, "b");
        *io.value.lock().unwrap() = "Bamb".into();
        // The next input flushes the fill; Enter is pressed at the field.
        r.key(&io, "Enter");
        let steps = r.finish(&io);
        let steps: Vec<Step> = steps.into_iter().map(|r| r.step).collect();
        assert_eq!(
            steps,
            vec![
                Step::Click { target: Target { role: Some("button".into()), name: Some("Add".into()), ..Target::default() } },
                Step::Fill { target: Target { label: Some("Name".into()), ..Target::default() }, value: "Bamb".into() },
                Step::Press { key: "Enter".into(), target: Some(Target { label: Some("Name".into()), ..Target::default() }) },
            ]
        );
    }

    #[test]
    fn requests_and_navigation_add_a_wait_and_the_route() {
        let io = Fake::new();
        let mut r = Recorder::new();
        *io.at.lock().unwrap() = button("Save");
        click(&mut r, &io, 5.0);
        // The click made a request and moved the route.
        *io.requests.lock().unwrap() = 1;
        *io.href.lock().unwrap() = "/saved".into();
        *io.at.lock().unwrap() = button("Back");
        click(&mut r, &io, 6.0);
        // A full page load: the counter is gone from the new document.
        *io.fresh.lock().unwrap() = true;
        let rec = r.finish(&io);
        let steps: Vec<&Step> = rec.iter().map(|r| &r.step).collect();
        assert!(matches!(steps[0], Step::Click { .. }));
        assert_eq!(steps[1], &Step::Wait { target: None, ms: None }, "a wait follows the request: {steps:?}");
        assert_eq!(rec[0].route_after.as_deref(), Some("/saved"));
        assert!(matches!(steps[2], Step::Click { .. }));
        assert!(rec[2].navigated);
        assert_eq!(steps.len(), 4, "{steps:?}");
    }

    #[test]
    fn checkboxes_drags_and_empty_hits() {
        let io = Fake::new();
        let mut r = Recorder::new();
        let mut cb = serde_json::json!({ "tag": "input", "role": "checkbox", "name": "Agree", "type": "checkbox", "checked": false, "textField": false, "target": { "role": "checkbox", "name": "Agree" } });
        *io.at.lock().unwrap() = cb.clone();
        click(&mut r, &io, 5.0);
        cb["checked"] = true.into();
        *io.at.lock().unwrap() = cb;
        click(&mut r, &io, 5.0);
        // A drag is not a click.
        r.mouse(&io, Mouse::Down, 0.0, 0.0);
        r.mouse(&io, Mouse::Up, 100.0, 0.0);
        *io.at.lock().unwrap() = Value::Null;
        click(&mut r, &io, 7.0);
        let steps = r.steps();
        assert!(matches!(steps[0], Step::Check { .. }), "{steps:?}");
        assert!(matches!(steps[1], Step::Uncheck { .. }));
        assert_eq!(steps.len(), 2);
    }
}

/// A link from a recording: the first step is the link's action on its element, the rest are
/// `steps_between` (what followed: more typing, waits). `None` when the first step has no
/// element (a bare key or typed text) or there are no steps.
pub fn link_from_steps(id: &str, from: &str, to: &str, steps: &[Step]) -> Option<super::model::Link> {
    use super::model::{Action, Link};
    let (action, element, value) = match steps.first()? {
        Step::Click { target } => (Action::Click, target.clone(), None),
        Step::Hover { target } => (Action::Hover, target.clone(), None),
        Step::Check { target } => (Action::Check, target.clone(), None),
        Step::Uncheck { target } => (Action::Uncheck, target.clone(), None),
        Step::Fill { target, value } => (Action::Fill, target.clone(), Some(value.clone())),
        Step::Press { key, target: Some(t) } if key == "Enter" => (Action::Submit, t.clone(), None),
        Step::Press { key, target: Some(t) } => (Action::Press, t.clone(), Some(key.clone())),
        _ => return None,
    };
    Some(Link { id: id.to_owned(), from: from.to_owned(), to: to.to_owned(), element, action, value, steps_between: steps[1..].to_vec() })
}
