//! CSS View Transitions (`document.startViewTransition`, `Element.startViewTransition`): the
//! per-scope lifecycle and captured rendering state, created on first use.

use std::{rc::Rc, sync::{Arc, Mutex}};

use pyro_js::{JsError, JsResult, Scope, Value};

use crate::page::PageDom;

type Boxes = Arc<[pyro_dom::geometry::TransitionBox]>;
pub(crate) type Captures = rustc_hash::FxHashMap<u64, Capture>;

#[derive(Default, Debug)]
pub(crate) struct Quota {
    used: Mutex<Usage>,
}

#[derive(Default, Debug)]
struct Usage {
    slots: usize,
    pixels: u64,
    work: u64,
    failures: [u64; 2],
    window: Option<std::time::Instant>,
}

#[derive(Debug)]
struct Reservation {
    scope: bool,
    child: bool,
    quota: Arc<Quota>,
    pixels: u64,
    work: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut used = self.quota.used.lock().unwrap();
        used.slots -= usize::from(self.scope);
        used.pixels -= self.pixels;
        used.work -= self.work;
    }
}

impl Usage {
    fn refresh(&mut self) {
        let now = std::time::Instant::now();
        if self.window.is_none_or(|start| now.duration_since(start).as_secs() >= 1) {
            self.window = Some(now);
            self.failures = [0; 2];
        }
    }
}

impl pyro_dom::geometry::TransitionLease for Reservation {
    fn debit_failure(&self, spent: u64) {
        let mut used = self.quota.used.lock().unwrap();
        used.refresh();
        let debt = &mut used.failures[usize::from(self.child)];
        *debt = debt.saturating_add(spent).min(if self.child { 3 << 16 } else { 1 << 18 });
    }
}

impl Reservation {
    fn attempt(&self, prep: u64, old: bool) -> Option<Self> {
        let mut used = self.quota.used.lock().unwrap();
        used.refresh();
        let work_limit: u64 = if self.child { 3 << 16 } else { 1 << 18 };
        let pixel_limit: u64 = if self.child { 3 << 22 } else { 1 << 24 };
        let work = work_limit.checked_sub(used.work + used.failures.iter().sum::<u64>())?;
        let pixels = pixel_limit.saturating_sub(used.pixels);
        if work <= prep || (old && pixels == 0) { return None; }
        used.work += work;
        used.pixels += pixels;
        Some(Self { scope: false, child: self.child, quota: self.quota.clone(), pixels, work })
    }

    fn failed(&self, remaining: u64) {
        pyro_dom::geometry::TransitionLease::debit_failure(self, self.work.saturating_sub(remaining));
    }
}

pub(crate) struct Capture {
    reservation: Arc<Reservation>,
    old: Boxes,
    new: Boxes,
    paused: Option<Arc<pyro_dom::geometry::TransitionBox>>,
    samples: Arc<[(usize, usize, f64)]>,
    scripted: Arc<[(String, String)]>,
    tree: Option<(std::rc::Weak<dyn pyro_dom::geometry::GeometrySource>, u64)>,
    /// The transition root's render key once the old state is captured (so screenshots taken while
    /// rendering is suppressed during the update callback still paint the old snapshot).
    root_key: Option<u64>,
    /// The document's snapshot containing block (its layout viewport) when the old state was captured.
    size: Option<(u32, u32)>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some((source, root)) = self.tree.take() { if let Some(source) = source.upgrade() { source.clear_transition_boxes(root); } }
    }
}

/// The top-level page above `page` and how many frames up it is, or `None` when a
/// document on the way is detached or disposed (not fully active).
fn top_page(mut page: Rc<PageDom>) -> Option<(Rc<PageDom>, usize)> {
    for depth in 0..64 {
        if page.is_detached() || page.is_disposed() { return None; }
        if page.hooks().is_some() {
            match page.container() {
                crate::page::FrameContainer::Frame(parent, _) => { page = parent; continue; }
                crate::page::FrameContainer::Detached => return None,
                crate::page::FrameContainer::Top => (),
            }
        }
        return Some((page, depth));
    }
    None
}

fn admit(page: Rc<PageDom>, local_slots: usize) -> Option<Capture> {
    let (page, depth) = top_page(page)?;
    let quota = page.transition_quota.borrow_mut().get_or_insert_with(Default::default).clone();
    let mut used = quota.used.lock().unwrap();
    let child = depth > 0;
    if used.slots >= 16 || (child && (used.slots >= 12 || local_slots >= 4)) { return None; }
    used.slots += 1;
    drop(used);
    Some(Capture { reservation: Arc::new(Reservation { scope:true, child, quota, pixels: 0, work: 0 }), old: Default::default(), new: Default::default(), paused: None, samples: Default::default(), scripted: Default::default(), tree: None, root_key: None, size: None })
}

pub(crate) static MODULE: crate::lazy_module::LazyModule = crate::lazy_module::LazyModule {
    key: "lpViewTransition",
    source: include_str!("view_transition.js"),
    url: "pyro://internal/view_transition.js",
    natives: Some(natives),
};

fn natives<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Object<'s>> {
    let capture = s.function("captureValid", |s, _, args| {
        let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.boolean(false)) };
        let page = root.page();
        let key = pyro_dom::snapshot::render_key(root.id);
        let Some(scope) = s.unwrap::<crate::node::Node>(args.get(3)) else { return Ok(s.boolean(false)) };
        let scope_key = pyro_dom::snapshot::render_key(scope.id);
        let mut captures = page.transition_captures.borrow_mut();
        if args.get(2).to_bool() {
            if let Some(map) = captures.as_mut() { map.remove(&scope_key); if map.is_empty() { *captures = None; } }
            return Ok(s.boolean(true));
        }
        let old = args.get(1).to_bool();
        if args.get(4).to_bool() {
            if captures.as_ref().is_some_and(|map| map.contains_key(&scope_key)) { return Ok(s.boolean(false)); }
            let Some(record) = admit(page.clone(), captures.as_ref().map_or(0, |map| map.len())) else { return Ok(s.boolean(false)); };
            captures.get_or_insert_with(Default::default).insert(scope_key, record);
            return Ok(s.boolean(true));
        }
        // The elements the other transitions captured: an element takes part in one transition at a
        // time, so a scope's transition whose old state would capture one of them is skipped, with
        // InvalidStateError (Chrome; WPT css-view-transitions `scoped/collision`).
        let others: rustc_hash::FxHashSet<u64> = if old {
            captures.as_ref().map(|map| map.iter().filter(|(k, _)| **k != scope_key).flat_map(|(_, r)| r.old.iter().chain(r.new.iter()).map(|b| b.key)).collect()).unwrap_or_default()
        } else {
            Default::default()
        };
        let Some(record) = captures.as_mut().and_then(|map| map.get_mut(&scope_key)) else { return Ok(s.boolean(false)); };
        let Some(reservation) = Arc::get_mut(&mut record.reservation) else { return Ok(s.boolean(false)); };
        let prep = u64::from(page.dom.borrow().slot_count()) + 1;
        let Some(mut attempt) = reservation.attempt(prep, old) else { return Ok(s.boolean(false)); };
        let mut work = attempt.work - prep;
        // A document's transition runs in the snapshot containing block of its old state: a window resized
        // before the new state is captured skips it (css-view-transitions-1 "capture the new state").
        // (After the attempt is debited: one refused for want of budget lays nothing out and syncs no
        // viewport, however often it is tried.)
        if scope.id != root.id {
            let size = page.layout().viewport_metrics().layout;
            if old { record.size = Some(size); } else if record.size.is_some_and(|before| before != size) { attempt.failed(work); return Ok(s.boolean(false)); }
        }
        let dom = page.dom.borrow();
        if page.is_hidden() || !dom.is_connected(root.id).unwrap_or(false) { attempt.failed(work); return Ok(s.boolean(false)); }
        drop(dom);
        let child_transitions = if old {
            page.hooks().map(|h| h.refresh_transition_frame_documents()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let Some(source) = pyro_raster::capture::scope(&mut work, |_| {
            let layout = page.layout();
            if layout.push_scroll() {
                layout.set_scroll_pushed_at(crate::event::page_now_ms(&page));
            }
            layout.synced_geometry_source(&page.dom.borrow()).cloned()
        }) else { attempt.failed(work); return Ok(s.boolean(false)); };
        let Some(source) = source else { return Ok(s.boolean(true)); };
        // An element scope (its own transition root) that cannot take layout containment (a
        // non-atomic inline, `display: contents`, an internal table box but a cell) fails both of
        // its captures (Chrome; WPT `scoped/element-scoped-containment-invalid-state`).
        if scope.id == root.id && !source.layout_containment_eligible(key) { attempt.failed(work); return Ok(s.boolean(false)); }
        let result = source.capture_transition_with_frames(key, old, attempt.pixels, &mut work, &child_transitions);
        let Some(boxes) = result else { attempt.failed(work); return Ok(s.boolean(false)); };
        if boxes.iter().any(|item| others.contains(&item.key)) { attempt.failed(work); return Ok(s.boolean(false)); }
        if old {
            let mut old_pixels: u64 = boxes.iter().filter_map(|item| item.rgba.as_ref()).map(|img| img.len() as u64 / 4).sum();
            let paused = if scope.id == root.id {
                let remaining = attempt.pixels.saturating_sub(old_pixels);
                let Some(paused) = source.capture_paused_transition_scope(key, remaining, &mut work) else {
                    attempt.failed(work);
                    return Ok(s.boolean(false));
                };
                if let Some(img) = paused.as_ref().and_then(|bx| bx.rgba.as_ref()) {
                    old_pixels += img.len() as u64 / 4;
                }
                paused.map(Arc::new)
            } else {
                None
            };
            reservation.pixels = old_pixels;
            attempt.pixels = attempt.pixels.saturating_sub(reservation.pixels);
            record.old = boxes.into();
            record.paused = paused;
            record.root_key = Some(key);
        } else {
            let cost = 1 + 4 * (record.old.len() + boxes.len()) as u64;
            let Some(left) = work.checked_sub(cost) else { attempt.failed(0); return Ok(s.boolean(false)); };
            work = left;
            if !source.set_transition_boxes(key, &record.old, &boxes) { attempt.failed(work); return Ok(s.boolean(false)); }
            record.tree = Some((Rc::downgrade(&source), key));
            record.new = boxes.into();
        }
        reservation.work += attempt.work - work;
        attempt.work = work;
        Ok(s.boolean(true))
    })?;
    // Whether a document's window was resized since its old state was captured (its running
    // transition is then skipped).
    let resized = s.function("sizeChanged", |s, _, args| {
        let (Some(root), Some(scope)) = (s.unwrap::<crate::node::Node>(args.get(0)), s.unwrap::<crate::node::Node>(args.get(1))) else { return Ok(s.boolean(false)); };
        if scope.id == root.id { return Ok(s.boolean(false)); }
        let page = root.page();
        let size = page.layout().viewport_metrics().layout;
        let captures = page.transition_captures.borrow();
        let scope_key = pyro_dom::snapshot::render_key(scope.id);
        Ok(s.boolean(captures.as_ref().and_then(|map| map.get(&scope_key)).and_then(|record| record.size).is_some_and(|before| before != size)))
    })?;
    let sync_geometry = s.function("syncGeometry", |s, _, args| {
        let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.boolean(false)) };
        let page = root.page();
        let key = pyro_dom::snapshot::render_key(root.id);
        let scope_key = s.unwrap::<crate::node::Node>(args.get(1))
            .map(|n| pyro_dom::snapshot::render_key(n.id))
            .unwrap_or(key);
        let (source, mut work, existing) = {
            let captures = page.transition_captures.borrow();
            let Some(record) = captures.as_ref().and_then(|m| m.get(&scope_key)) else {
                return Ok(s.boolean(false));
            };
            if record.tree.is_none() { return Ok(s.boolean(true)); }
            let work = (u64::from(page.dom.borrow().slot_count()) + 1).max(4096);
            let layout = page.layout();
            if layout.push_scroll() {
                layout.set_scroll_pushed_at(crate::event::page_now_ms(&page));
            }
            let Some(source) = layout.synced_geometry_source(&page.dom.borrow()).cloned() else {
                return Ok(s.boolean(true));
            };
            (source, work, record.new.clone())
        };
        let Some(fresh) = source.capture_transition_with_frames(key, false, 0, &mut work, &[]) else {
            return Ok(s.boolean(false));
        };
        let mut updated: Vec<pyro_dom::geometry::TransitionBox> = existing.iter().cloned().collect();
        let mut changed = false;
        for item in &mut updated {
            let Some(f) = fresh.iter().find(|f| f.key == item.key) else { continue };
            if item.size != f.size
                || item.transform != f.transform
                || item.transform_3d != f.transform_3d
                || item.containing_group != f.containing_group
                || item.children_border != f.children_border
                || item.children_border_insets != f.children_border_insets
            {
                item.size = f.size;
                item.transform = f.transform;
                item.transform_3d = f.transform_3d;
                item.containing_group = f.containing_group.clone();
                item.children_border = f.children_border.clone();
                item.children_border_insets = f.children_border_insets;
                changed = true;
            }
        }
        if changed {
            let old = {
                let captures = page.transition_captures.borrow();
                captures.as_ref().and_then(|m| m.get(&scope_key)).map(|r| r.old.clone())
            };
            let Some(old) = old else { return Ok(s.boolean(false)); };
            if !source.update_transition_new_boxes(key, &old, &updated) {
                return Ok(s.boolean(false));
            }
            if let Some(record) = page.transition_captures.borrow_mut().as_mut().and_then(|m| m.get_mut(&scope_key)) {
                record.new = updated.into();
            }
        }
        Ok(s.boolean(true))
    })?;
    let animations = s.function("transitionAnimations", |s, _, args| {
        let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.null()); };
        let page = root.page();
        let key = pyro_dom::snapshot::render_key(root.id);
        let styles = {
            let dom = page.dom.borrow();
            let layout = page.layout();
            layout.synced_geometry_source(&dom).map(|source| source.transition_animation_styles(key)).unwrap_or(Some(Vec::new()))
        };
        let Some(styles) = styles else { return Ok(s.null()); };
        let mut runs = Vec::new();
        for (index,pseudo, style) in styles {
            for run in pyro_dom::timing::AnimationTiming::from_transition_box(&style) {
                runs.push(s.array(&[s.number(index as f64),s.number(run.index as f64),s.string(&pseudo), s.string(&run.name), s.number(run.delay_ms), s.number(run.duration_ms), s.number(run.iterations), s.string(&run.style.direction), s.string(&run.style.fill), s.string(&run.style.easing.as_deref().map_or_else(|| "ease".to_owned(), pyro_dom::timing::shown_easing)), s.boolean(run.style.paused)])?.value());
            }
        }
        let entries = s.array(&runs)?.value();
        if args.get(1).to_bool() { Ok(entries) } else { crate::animations::view_runs(s, &page, args.get(0), entries) }
    })?;
    let out = s.object();
    out.set_atom("captureValid", capture.value())?;
    out.set_atom("sizeChanged", resized.value())?;
    // A document-scoped transition suppresses its document's rendering from the old state's capture
    // until its update callback is done (frame callbacks and CSS animations wait, input targets the root).
    let suppress = s.function("suppressRendering", |s, _, args| {
        if let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) {
            root.page().set_view_transition_suppressed(args.get(1).to_bool());
        }
        Ok(s.undefined())
    })?;
    out.set_atom("suppressRendering", suppress.value())?;
    out.set_atom("syncGeometry", sync_geometry.value())?;
    out.set_atom("transitionAnimations", animations.value())?;
    let sample = s.function("sample",|s,_,args| {
        let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.boolean(false)); };
        let Some(list) = args.get(1).as_object() else { return Ok(s.boolean(false)); };
        let len = list.get("length")?.to_number()? as u32;
        if len > 3072 || len % 3 != 0 { return Ok(s.boolean(false)); }
        let mut values = Vec::with_capacity((len/3) as usize);
        for offset in (0..len).step_by(3) { values.push((list.get_index(offset)?.to_number()? as usize,list.get_index(offset+1)?.to_number()? as usize,list.get_index(offset+2)?.to_number()?)); }
        let mut scripted = Vec::new();
        if let Some(slist) = args.get(2).as_object() {
            let slen = slist.get("length")?.to_number()? as u32;
            if slen <= 2048 && slen % 2 == 0 {
                scripted.reserve((slen / 2) as usize);
                for offset in (0..slen).step_by(2) {
                    scripted.push((slist.get_index(offset)?.to_string()?, slist.get_index(offset + 1)?.to_string()?));
                }
            }
        }
        let page = root.page();
        let dom = page.dom.borrow();
        let layout = page.layout();
        let key = pyro_dom::snapshot::render_key(root.id);
        let success = layout.synced_geometry_source(&dom).is_none_or(|source| {
            source.set_transition_samples(key, &values) && source.set_transition_scripted(key, &scripted)
        });
        if success {
            if let Some(record) = page.transition_captures.borrow_mut().as_mut().and_then(|captures| captures.values_mut().find(|r| r.tree.as_ref().is_some_and(|(_,root)| *root == key))) {
                record.samples = values.into();
                record.scripted = scripted.into();
            }
        }
        Ok(s.boolean(success))
    })?;
    out.set_atom("sample",sample.value())?;
    // Whether an update callback comes from a realm that is gone (a removed
    // iframe's): it is not run and the transition aborts, as in Chrome.
    let gone = s.function("callbackGone", |s, _, args| {
        Ok(s.boolean(args.get(0).as_object().is_some_and(|callback| s.object_realm_gone(callback))))
    })?;
    out.set_atom("callbackGone", gone.value())?;
    // The state of the scope of an element-scoped view transition (`Dom::set_view_transition_scope`):
    // 0 none, 1 active, 2 active and keeping its size (until its update callback is done). A
    // document scope has none.
    let scope_state = s.function("scopeState", |s, _, args| {
        let Some(scope) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.undefined()) };
        let state = match args.get(1).to_number()? as u8 { 1 => Some(false), 2 => Some(true), _ => None };
        let page = scope.page();
        let mut dom = page.dom.borrow_mut();
        if dom.node(scope.id).ok().is_some_and(|node| node.element().is_some()) {
            dom.set_view_transition_scope(scope.id, state);
        }
        Ok(s.undefined())
    })?;
    out.set_atom("scopeState", scope_state.value())?;
    // The root of an active view transition (`:active-view-transition`, and the types
    // `:active-view-transition-type()` matches: `Dom::set_view_transition_active`); no list: no
    // longer active.
    let active_state = s.function("activeState", |s, _, args| {
        let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.undefined()) };
        let types = match args.get(1).as_object() {
            Some(list) => {
                let len = (list.get("length")?.to_number()? as u32).min(4096);
                let mut types = Vec::with_capacity(len as usize);
                for index in 0..len {
                    let ty = list.get_index(index)?.to_string()?;
                    // The reserved types never match (css-view-transitions-2 `:active-view-transition-type()`).
                    if !ty.eq_ignore_ascii_case("none") && !ty.to_ascii_lowercase().starts_with("-ua-") { types.push(ty); }
                }
                Some(types)
            }
            None => None,
        };
        let page = root.page();
        let mut dom = page.dom.borrow_mut();
        if dom.node(root.id).ok().is_some_and(|node| node.element().is_some()) {
            dom.set_view_transition_active(root.id, types);
        }
        Ok(s.undefined())
    })?;
    out.set_atom("activeState", active_state.value())?;
    // The CSS animation events of a view-transition pseudo-element's animation (css-animations-2 § 4.2
    // "animation events"), at the transition's root: `animationstart`, `animationend` or
    // `animationcancel` with the animation's name, elapsed time (seconds) and pseudo-element
    // (`::view-transition-group(x)`). The pseudo-elements are no nodes, so the event target is the
    // originating element, as for a `::before`'s.
    let animation_event = s.function("animationEvent", |s, _, args| {
        let Some(root) = s.unwrap::<crate::node::Node>(args.get(0)) else { return Ok(s.undefined()) };
        let ty = args.get(1).to_string()?;
        let ty = match ty.as_str() {
            "animationstart" => "animationstart",
            "animationend" => "animationend",
            "animationcancel" => "animationcancel",
            _ => return Ok(s.undefined()),
        };
        let page = root.page();
        if page.is_disposed() { return Ok(s.undefined()); }
        let event = crate::event::EventCore::trusted(&page, crate::event::EventInterface::AnimationEvent, ty, true, false);
        {
            let mut fields = event.fields.borrow_mut();
            fields.animation_name = args.get(2).to_string()?;
            fields.elapsed_time = args.get(3).to_number()?;
            fields.pseudo_element = args.get(4).to_string()?;
        }
        crate::target::fire_at_node(&page, root.id, &event);
        Ok(s.undefined())
    })?;
    out.set_atom("animationEvent", animation_event.value())?;
    // Whether the transition root's document is hidden (its running transition is then skipped).
    let hidden = s.function("isHidden", |s, _, args| {
        Ok(s.boolean(s.unwrap::<crate::node::Node>(args.get(0)).is_some_and(|root| root.page().is_hidden())))
    })?;
    out.set_atom("isHidden", hidden.value())?;
    Ok(out)
}

fn unavailable() -> JsError {
    JsError::Type("ViewTransition is unavailable".into())
}

impl PageDom {
    pub fn reserve_transition_job(&self, top_document: &str, frames: &mut [pyro_dom::geometry::TransitionFrame]) {
        if frames.is_empty() || frames.len() > 16 { return; }
        let quota = self.transition_quota.borrow();
        let Some(quota) = quota.as_ref() else { return; };
        for child in [true, false] {
            let mut matching = frames.iter_mut().filter(|frame| (frame.document != top_document) == child).peekable();
            if matching.peek().is_none() { continue; }
            let job = quota.reserve_job(child);
            for frame in matching { frame.job = job.clone(); }
        }
    }
    pub fn transition_frames(&self, document: &str, out: &mut Vec<pyro_dom::geometry::TransitionFrame>) {
        let captures = self.transition_captures.borrow();
        let Some(map) = captures.as_ref() else { return };
        for record in map.values() {
            let Some(root) = record.tree.as_ref().map(|(_, root)| *root).or(record.root_key.filter(|_| !record.old.is_empty() || record.paused.is_some())) else { continue };
            out.push(pyro_dom::geometry::TransitionFrame { document: document.to_owned(), root,
                old: record.old.clone(), new: record.new.clone(), paused: record.paused.clone(), samples: record.samples.clone(), scripted: record.scripted.clone(), reservation: record.reservation.clone(), job: None });
        }
    }
}

impl Quota {
    fn reserve_job(self: &Arc<Self>, child: bool) -> Option<Arc<pyro_dom::geometry::TransitionJob>> {
        use pyro_dom::geometry::{TransitionAllowance, TransitionJob};
        let source = Reservation { scope:false, child, quota: self.clone(), pixels:0, work:0 };
        let lease = Arc::new(source.attempt(0, true)?);
        let (work, pixels) = (lease.work, lease.pixels);
        Some(Arc::new(TransitionJob { remaining: Mutex::new(TransitionAllowance { pixels, work }), lease }))
    }
}

#[test]
fn view_transition_overlapping_job_admission_charges_once_until_last_frame_drops() {
    let quota = Arc::new(Quota::default());
    quota.used.lock().unwrap().pixels = 123;
    let frame = quota.reserve_job(false).unwrap();
    assert_eq!(frame.remaining.lock().unwrap().pixels, (1 << 24) - 123);
    let child = frame.clone();
    drop(frame);
    assert_eq!((0..1000).filter_map(|_| quota.reserve_job(false)).count(), 0);
    drop(child);
    assert_eq!(quota.used.lock().unwrap().pixels, 123);
    assert!(quota.reserve_job(false).is_some());
}

#[test]
fn view_transition_failed_child_jobs_cannot_retry_or_deny_top() {
    let quota = Arc::new(Quota::default());
    let child = quota.reserve_job(true).unwrap();
    let cost = child.remaining.lock().unwrap().work;
    child.lease.debit_failure(cost);
    drop(child);
    assert_eq!((0..100).filter_map(|_| quota.reserve_job(true)).count(), 0);
    assert_eq!(quota.reserve_job(false).unwrap().remaining.lock().unwrap().work, (1 << 18) - cost);
}

/// How long a document's captured old state waits for the document its navigation commits to be
/// revealed (css-view-transitions-2 skips an outbound transition that the new document does not
/// reveal in time; Chrome waits 4 s).
const INBOUND_WAIT: std::time::Duration = std::time::Duration::from_secs(4);

/// The old state of a document whose navigation started an outbound cross-document view
/// transition, handed to the document the navigation commits (`PageDom::set_inbound_transition`).
/// It holds the captured images (bounded by the old document's reservation, which it outlives).
pub struct Outbound {
    /// Counted in [`LIVE_OUTBOUND`] while it lives.
    _live: LiveOutbound,
    old: Boxes,
    /// The old document's snapshot containing block.
    size: (u32, u32),
    /// The origin of the old document: only a document of this origin takes the state.
    origin: String,
    created: std::time::Instant,
}

/// Outbound states alive on this thread (this browser): their images are charged to no quota while
/// they wait for the next document, so their number is capped instead.
const MAX_LIVE_OUTBOUND: usize = 4;
thread_local! {
    static LIVE_OUTBOUND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// For a browser thread about to serve another client ([`crate::thread_state::reset_thread`]): every old state
/// handed over by a document of the pages that are gone must be gone too (each is dropped with the document it was
/// for, or after its 4 s expiry). Names the static while one is still alive.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    (LIVE_OUTBOUND.with(std::cell::Cell::get) != 0).then_some("view_transition::LIVE_OUTBOUND")
}

struct LiveOutbound;

impl LiveOutbound {
    fn take() -> Option<Self> {
        LIVE_OUTBOUND.with(|n| (n.get() < MAX_LIVE_OUTBOUND).then(|| { n.set(n.get() + 1); LiveOutbound }))
    }
}

impl Drop for LiveOutbound {
    fn drop(&mut self) {
        LIVE_OUTBOUND.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

impl Outbound {
    pub fn origin(&self) -> &str {
        &self.origin
    }
}

/// The document's resolved `@view-transition` rule (`(navigation is auto, types)`).
fn rule_of(page: &PageDom) -> Option<(bool, Vec<String>)> {
    let dom = page.dom.borrow();
    let layout = page.layout();
    let rule = layout.synced_geometry_source(&dom)?.view_transition_rule();
    rule
}

/// The types of the outbound transition `page`'s document starts when a cross-document navigation
/// replaces it, `None` when it starts none: it must be revealed (a document the user never saw
/// has no state to transition from), visible and run script, and its rule must opt in.
pub fn outbound_types(page: &PageDom) -> Option<Vec<String>> {
    if !page.is_revealed() || page.is_hidden() || page.is_disposed() || page.scripting_disabled() { return None; }
    let (auto, types) = rule_of(page)?;
    auto.then_some(types)
}

/// The `ViewTransition` of a `pageswap` event (css-view-transitions-2 "setup the outbound
/// transition"): created before the event, so its listeners can read `types` or skip it. `None`:
/// the document admits no more transitions.
pub fn start_outbound(s: &Scope<'_>, page: &Rc<PageDom>, types: &[String]) -> Option<pyro_js::Persistent> {
    let document = page.document();
    let root = page.dom.borrow().document_element(document).ok().flatten()?;
    let scope = crate::node::wrap_node(s, page, document).ok()?.value();
    let root = crate::node::wrap_node(s, page, root).ok()?.value();
    let types: Vec<_> = types.iter().map(|ty| s.string(ty)).collect();
    let types = s.array(&types).ok()?.value();
    let transition = MODULE.helper(s, page, "startOutbound", &[scope, root, types]).ok()?;
    transition.as_object().map(|_| pyro_js::Persistent::new(s, transition))
}

/// Captures the old state of the document once `pageswap`'s listeners ran (step "capture the old
/// state"), and takes it from the document's captures for the next document. `None`: script skipped
/// the transition, or the state cannot be captured.
pub fn finish_outbound(
    s: &Scope<'_>, page: &Rc<PageDom>, transition: &pyro_js::Persistent, origin: &str, started: std::time::Instant,
) -> Option<Outbound> {
    // A `pageswap` that kept the thread for longer than the wait aborts the transition (Chrome; WPT `pageswap-long-delay`).
    if started.elapsed() > INBOUND_WAIT { return None; }
    if !MODULE.helper(s, page, "captureOutbound", &[transition.get(s)]).ok()?.to_bool() { return None; }
    let key = pyro_dom::snapshot::render_key(page.document());
    let mut captures = page.transition_captures.borrow_mut();
    let map = captures.as_mut()?;
    let record = map.remove(&key)?;
    if map.is_empty() { *captures = None; }
    // (The old document's reservation goes with `record`: the images stay, bounded by it.)
    let (old, size) = (record.old.clone(), record.size?);
    // The capture itself took time: a `pageswap` + capture past the wait still aborts.
    if started.elapsed() > INBOUND_WAIT { return None; }
    Some(Outbound { _live: LiveOutbound::take()?, old, size, origin: origin.to_owned(), created: started })
}

/// Installs `from` as the old state of the document's own transition (the scope's capture).
fn adopt(page: &Rc<PageDom>, from: &Outbound) -> bool {
    let key = pyro_dom::snapshot::render_key(page.document());
    let mut captures = page.transition_captures.borrow_mut();
    if captures.as_ref().is_some_and(|map| map.contains_key(&key)) { return false; }
    let Some(mut record) = admit(page.clone(), captures.as_ref().map_or(0, |map| map.len())) else { return false };
    let pixels: u64 = from.old.iter().filter_map(|item| item.rgba.as_ref()).map(|img| img.len() as u64 / 4).sum();
    let Some(reservation) = Arc::get_mut(&mut record.reservation) else { return false };
    // The images count against this document's budget like ones it captured itself.
    let limit: u64 = if reservation.child { 3 << 22 } else { 1 << 24 };
    {
        let mut used = reservation.quota.used.lock().unwrap();
        if used.pixels + pixels > limit { return false; }
        used.pixels += pixels;
    }
    reservation.pixels = pixels;
    // The old boxes name elements of the old document: their keys mean nothing here (they could
    // name an unrelated element of this one), so each gets a key no element has.
    record.old = from.old.iter().enumerate().map(|(i, item)| { let mut item = item.clone(); item.key = u64::MAX - i as u64; item }).collect::<Vec<_>>().into();
    record.size = Some(from.size);
    captures.get_or_insert_with(Default::default).insert(key, record);
    true
}

/// The `ViewTransition` of a `pagereveal` event (css-view-transitions-2 "setup the inbound
/// transition"): the old document's state, when it is not stale, the document opts in and shows.
/// The caller made sure the old document was of this document's origin.
pub fn start_inbound(s: &Scope<'_>, page: &Rc<PageDom>, from: Outbound) -> Option<pyro_js::Persistent> {
    if from.created.elapsed() > INBOUND_WAIT || page.is_hidden() { return None; }
    let (auto, types) = rule_of(page)?;
    if !auto || !adopt(page, &from) { return None; }
    let document = page.document();
    let started = (|| {
        let root = page.dom.borrow().document_element(document).ok().flatten()?;
        let scope = crate::node::wrap_node(s, page, document).ok()?.value();
        let root = crate::node::wrap_node(s, page, root).ok()?.value();
        let types: Vec<_> = types.iter().map(|ty| s.string(ty)).collect();
        let types = s.array(&types).ok()?.value();
        page.has_view_transition_module.set(true);
        let transition = MODULE.helper(s, page, "startInbound", &[scope, root, types]).ok()?;
        transition.as_object().map(|_| pyro_js::Persistent::new(s, transition))
    })();
    if started.is_none() {
        let key = pyro_dom::snapshot::render_key(document);
        if let Some(map) = page.transition_captures.borrow_mut().as_mut() { map.remove(&key); }
    }
    started
}

/// After `pagereveal`'s listeners ran: the inbound transition's update callback is done and its
/// new state is captured.
pub fn reveal_done(s: &Scope<'_>, page: &Rc<PageDom>, transition: &pyro_js::Persistent) {
    if let Err(e) = MODULE.helper(s, page, "revealed", &[transition.get(s)]) {
        s.report_exception(&e);
    }
}

pub(crate) fn scope_id(node: &crate::node::NodeData) -> pyro_dom::NodeId {
    let dom = node.page().dom.borrow();
    dom.owner_document(node.id).ok().flatten().filter(|&doc| dom.document_element(doc).ok().flatten() == Some(node.id)).unwrap_or(node.id)
}

pub(crate) fn active<'s>(s: &Scope<'s>, node: &crate::node::NodeData) -> JsResult<Value<'s>> {
    let Some(module) = MODULE.existing(s, node.page())? else { return Ok(s.null()) };
    let scope = crate::node::wrap_node(s, node.page(), scope_id(node))?.value();
    module.get("active")?.as_object().ok_or_else(unavailable)?.call(None, &[scope])
}

pub(crate) fn sync_if_active(s: &Scope<'_>, page: &Rc<PageDom>, el: pyro_dom::NodeId) {
    let Ok(Some(module)) = MODULE.existing(s, page) else { return };
    let scope_id = {
        let dom = page.dom.borrow();
        dom.owner_document(el).ok().flatten().filter(|&doc| dom.document_element(doc).ok().flatten() == Some(el)).unwrap_or(el)
    };
    let Ok(scope) = crate::node::wrap_node(s, page, scope_id) else { return };
    if let Ok(Some(func)) = module.get("syncSample").and_then(|v| Ok(v.as_object())) {
        let _ = func.call(None, &[scope.value()]);
    }
}

pub(crate) fn sync_all_if_active(s: &Scope<'_>, page: &Rc<PageDom>) {
    let Ok(Some(module)) = MODULE.existing(s, page) else { return };
    if let Ok(Some(func)) = module.get("syncSample").and_then(|v| Ok(v.as_object())) {
        let _ = func.call(None, &[]);
    }
}

pub(crate) fn skip_all_for_bfcache(s: &Scope<'_>, page: &Rc<PageDom>) {
    let Ok(Some(module)) = MODULE.existing(s, page) else { return };
    if let Ok(Some(func)) = module.get("skipAll").and_then(|v| Ok(v.as_object())) {
        let _ = func.call(None, &[]);
    }
}

/// `startViewTransition(callbackOptions)` on `scope` (a document, or an element for a scoped
/// transition), whose `transitionRoot` is `root`. A document that is not fully active (a
/// removed iframe's) returns a transition skipped with AbortError.
pub(crate) fn start<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    scope: Value<'s>,
    root: Value<'s>,
    arg: Value<'s>,
) -> JsResult<Value<'s>> {
    let inactive = top_page(page.clone()).is_none();
    page.has_view_transition_module.set(true);
    MODULE.helper(s, page, "start", &[scope, root, arg, s.boolean(page.is_hidden()), s.boolean(inactive)])
}
