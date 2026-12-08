//! Long Tasks (lane perf-6): `PerformanceLongTaskTiming` and `TaskAttributionTiming`.
//!
//! A task of the event loop that took 50 ms or more (the task hook's own start and end, the
//! document's clock; `perf::task_finished` filters the threshold) is an entry of every document
//! whose script ran in it. Which documents those are comes from the engine: a document's realm
//! was entered from native code since the task began ([`ran_script`]: `pyro_js::reset_entered` at
//! each outermost task's boundaries). The task is the document's own: `name` is `self` and the one
//! `TaskAttributionTiming` has container type `window` and no container id, name or source (what
//! the spec gives a task attributed to the observer's own window).
//!
//! A document of the same frame tree that did not run script in the task is told about it by the
//! embedder ([`on_foreign_task`]): the culprit is the one frame whose script ran, and the entry's
//! `name` says how it relates to the observer (`same-origin-ancestor`, `same-origin-descendant`,
//! `same-origin`, `cross-origin-ancestor`, `cross-origin-descendant`, `cross-origin-unreachable`;
//! `multiple-contexts` when several frames ran script). The attribution of a culprit below the
//! observer or beside it names the container element (`iframe`, `frame`, `object` or `embed`; its
//! `id`, `name` and `src`/`data` attributes) when the observer may see it (the same origin, or a
//! frame its own document contains). A document of another page (a popup) is not told.
//!
//! A task a nested event loop ran inside another task (a sync request, `alert`) is no task of its
//! own: only the outer one counts, with the whole time it blocked the document
//! (`spin-eventloop-not-longtask`, `longtask-sync-xhr`).
//!
//! The entry's `duration` is the task's length in whole milliseconds (Chrome rounds it so). Cost
//! with the module enabled and no observer: nothing per task shorter than 50 ms (the hook returns
//! before any document is visited unless `loaf` keeps books); per long task and document that ran
//! script one small allocation and the buffer push (`buffered` observers read them later).

use std::rc::Rc;

use pyro_js::{ClassDef, IdentityKey, JsClass, JsResult, Scope, Value};

use crate::page::PageDom;
use crate::performance::{PerformanceEntry, PerformanceEntryData};

use super::timeline::{self, TimelineEntry};

/// Entry types this module makes real.
pub const ENTRY_TYPES: &[&str] = &["longtask"];
/// Entries come from the event loop's task hook and the engine's script entries.
pub const ENABLED: bool = true;

/// Hidden key of the cached `attribution` array on an entry's wrapper.
const ATTRIBUTION_KEY: &str = "lpLongTaskAttribution";

/// Whether script of `page`'s document ran in the task being reported (some realm of the document
/// was entered from native code since the task began).
pub(super) fn ran_script(page: &PageDom) -> bool {
    page.realms.borrow().values().any(|realm| realm.upgrade().is_some_and(|realm| realm.entered_since_reset()))
}

/// The frame element a task of another frame is attributed to (`TaskAttributionTiming`'s
/// `containerType`, `containerSrc`, `containerId` and `containerName`).
#[derive(Clone, Debug)]
pub struct Container {
    /// The element's tag name, lowercase: `iframe`, `frame`, `object` or `embed`.
    pub kind: String,
    /// The `src` (`data` for an `object`) attribute as authored.
    pub src: String,
    pub id: String,
    pub name: String,
}

struct LongTask {
    start: f64,
    duration: f64,
    /// `name`: `self` or how the culprit frame relates to the observer.
    name: &'static str,
    container: Option<Rc<Container>>,
}

/// The payload of a `PerformanceLongTaskTiming` / `TaskAttributionTiming` wrapper.
pub struct LongTaskData {
    base: PerformanceEntryData,
    container: Option<Rc<Container>>,
}

impl LongTaskData {
    /// `containerType`: the container element's tag, `window` for a task attributed to a window.
    fn container_type(&self) -> &str {
        self.container.as_deref().map_or("window", |c| c.kind.as_str())
    }

    fn container_field<'a>(&'a self, pick: impl Fn(&'a Container) -> &'a str) -> &'a str {
        self.container.as_deref().map_or("", pick)
    }
}

impl TimelineEntry for LongTask {
    fn entry_type(&self) -> &'static str {
        "longtask"
    }
    fn start_time(&self) -> f64 {
        self.start
    }
    fn duration(&self) -> f64 {
        self.duration
    }
    fn wrap<'s>(&self, s: &Scope<'s>, key: IdentityKey) -> JsResult<Value<'s>> {
        let base = PerformanceEntryData::new(self.name, "longtask", self.start, self.duration);
        Ok(s.wrap::<PerformanceLongTaskTiming>(LongTaskData { base, container: self.container.clone() }, Some(key))?.value())
    }
}

pub struct PerformanceLongTaskTiming;

impl JsClass for PerformanceLongTaskTiming {
    const NAME: &'static str = "PerformanceLongTaskTiming";
    type Data = LongTaskData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &LongTaskData| &d.base);
        def.getter_this("attribution", |s, d, this| attribution(s, d, this));
        def.method_this("toJSON", 0, |s, d, this, _a| {
            let o = s.object();
            o.set("name", s.string(&d.base.name))?;
            o.set("entryType", s.string(d.base.entry_type))?;
            o.set("startTime", s.number(d.base.start))?;
            o.set("duration", s.number(d.base.duration))?;
            let list = attribution(s, d, this)?;
            let item = list.as_object().map(|a| a.get_index(0)).transpose()?;
            let json = match item.and_then(|v| v.as_object()) {
                Some(item) => item.get("toJSON")?.as_object().map(|f| f.call(Some(item), &[])).transpose()?,
                None => None,
            };
            o.set("attribution", s.array(&json.into_iter().collect::<Vec<_>>())?.value())?;
            Ok(o.value())
        });
    }
}

/// `attribution`: the frozen array of the one `TaskAttributionTiming` (one array per wrapper, as
/// a [SameObject] FrozenArray is).
fn attribution<'s>(s: &Scope<'s>, entry: &LongTaskData, this: pyro_js::Object<'s>) -> JsResult<Value<'s>> {
    if let Some(list) = s.get_hidden(this, ATTRIBUTION_KEY)?.filter(|v| !v.is_undefined()) {
        return Ok(list);
    }
    let mut base = PerformanceEntryData::new("unknown", "taskattribution", 0.0, 0.0);
    base.navigation_id = entry.base.navigation_id;
    let item = s.wrap::<TaskAttributionTiming>(LongTaskData { base, container: entry.container.clone() }, None)?;
    let list = s.frozen_array(&[item.value()])?;
    s.set_hidden(this, ATTRIBUTION_KEY, list)?;
    Ok(list)
}

/// The culprit of a long task. Only the own-window attribution is made (see the module docs).
pub struct TaskAttributionTiming;

impl JsClass for TaskAttributionTiming {
    const NAME: &'static str = "TaskAttributionTiming";
    type Data = LongTaskData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &LongTaskData| &d.base);
        def.getter("containerType", |s, d| Ok(s.string(d.container_type())));
        def.getter("containerSrc", |s, d| Ok(s.string(d.container_field(|c| c.src.as_str()))));
        def.getter("containerId", |s, d| Ok(s.string(d.container_field(|c| c.id.as_str()))));
        def.getter("containerName", |s, d| Ok(s.string(d.container_field(|c| c.name.as_str()))));
        def.method("toJSON", 0, |s, d, _a| {
            let o = s.object();
            o.set("name", s.string(&d.base.name))?;
            o.set("entryType", s.string(d.base.entry_type))?;
            o.set("startTime", s.number(d.base.start))?;
            o.set("duration", s.number(d.base.duration))?;
            o.set("containerType", s.string(d.container_type()))?;
            o.set("containerSrc", s.string(d.container_field(|c| c.src.as_str())))?;
            o.set("containerId", s.string(d.container_field(|c| c.id.as_str())))?;
            o.set("containerName", s.string(d.container_field(|c| c.name.as_str())))?;
            Ok(o.value())
        });
    }
}

/// Registers the module's classes (`JsClass`es); called once per engine when ENABLED.
pub fn register(engine: &pyro_js::Engine) {
    engine.register::<PerformanceLongTaskTiming>();
    engine.register::<TaskAttributionTiming>();
}

/// A task of the event loop ended; called when ENABLED, for every document.
pub fn on_task(page: &Rc<PageDom>, task: &super::TaskInfo) {
    // A nested task is part of the task it ran in, which is reported whole.
    if task.is_nested() || page.is_disposed() || !ran_script(page) {
        return;
    }
    let duration = (task.end - task.start).round();
    timeline::queue_entry(page, Rc::new(LongTask { start: task.start, duration, name: "self", container: None }));
}

/// A long task ran script of other frames of `page`'s frame tree but none of `page`'s own document:
/// `name` is how the culprit relates to this observer ([`on_task`] says `self` for its own).
/// `task` is in `page`'s clock. Called by the embedder only for tasks of 50 ms or more.
pub fn on_foreign_task(page: &Rc<PageDom>, task: &super::TaskInfo, name: &'static str, container: Option<Container>) {
    if task.is_nested() || page.is_disposed() || task.end - task.start < super::LONG_TASK_MS {
        return;
    }
    let duration = (task.end - task.start).round();
    timeline::queue_entry(page, Rc::new(LongTask { start: task.start, duration, name, container: container.map(Rc::new) }));
}
