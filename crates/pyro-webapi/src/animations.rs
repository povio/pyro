//! Web Animations: `Element.animate()`, `Animation`, `KeyframeEffect`,
//! `document.timeline` and `getAnimations()`, made in JS (animations.js) on
//! a realm's first use of any of them, as streams.js is. Realms that never
//! animate pay one global accessor pair per interface name, and
//! `getAnimations()` answers `[]` without making the module unless CSS
//! animations or transitions run (`CSSAnimation`/`CSSTransition`, kept by
//! animation_events.rs from the first `getAnimations()` on).
//!
//! The script gets the page clock (`now`, which follows CDP virtual time),
//! one-shot timers on the page's event loop (`schedule`), Stylo's property
//! names (`cssName`) and the engine's record of each animation's state
//! (`report`, which animation_frame.rs samples into the cascade). Nothing
//! runs per frame: a playing animation has one timer, at its end.
use std::rc::Rc;

use pyro_js::{Args, ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value};

use crate::page::PageDom;
use crate::target::page_of;
use crate::window::WindowHost;

/// Kept on the realm's `navigator` (a hidden property), itself kept per realm.
const KEY: &str = "lpAnimations";

macro_rules! lazy_globals {
    ($def:ident, $($name:literal),+ $(,)?) => {
        $($def.global_value_accessor(
            $name,
            |s, w| global(s, w.page(), $name),
            |s, w, value| replace(s, w.page(), $name, value),
        );)+
    };
}

/// Adds the lazy interface names to pyro-browser's `Window` class.
pub(crate) fn define_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        "Animation",
        "AnimationEffect",
        "KeyframeEffect",
        "AnimationTimeline",
        "DocumentTimeline",
        "AnimationPlaybackEvent",
        "CSSAnimation",
        "CSSTransition",
        "ShadowAnimation",
        "ScrollTimeline",
        "ViewTimeline",
        "TimelineTrigger",
        "EventTrigger",
        "WorkletAnimation",
        "GroupEffect",
        "SequenceEffect",
        "AnimationNodeList",
    );
}

fn global<'s>(s: &Scope<'s>, page: &Rc<PageDom>, name: &str) -> JsResult<Value<'s>> {
    let value = if matches!(name, "GroupEffect" | "SequenceEffect" | "AnimationNodeList") {
        group_classes(s, page)?.get(name)?
    } else {
        module(s, page)?.get(name)?
    };
    replace(s, page, name, value)?;
    Ok(value)
}

fn group_classes<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Object<'s>> {
    let navigator = crate::window::navigator(s, page)?.as_object().ok_or_else(unavailable)?;
    if let Some(groups) = s.get_hidden(navigator, "lpAnimGroups")?.and_then(|v| v.as_object()) {
        return Ok(groups);
    }
    let factory = s
        .kept_value("anim group classes")
        .and_then(|v| v.as_object())
        .ok_or_else(unavailable)?;
    let page_clone = Rc::clone(page);
    let ensure_impl = s.function("ensureAnimGroups", move |s, _this, _a| {
        let m = module(s, &page_clone)?;
        m.get("_groupImpl")
    })?;
    let groups = factory.call(None, &[ensure_impl.value()])?;
    s.set_hidden(navigator, "lpAnimGroups", groups)?;
    groups.as_object().ok_or_else(unavailable)
}

/// Shadows the accessor with the interface object's usual data property.
fn replace(s: &Scope<'_>, page: &Rc<PageDom>, name: &str, value: Value<'_>) -> JsResult<()> {
    let define = page.define_properties.borrow().get(&s.realm_id()).map(|p| p.get(s));
    let define = define.and_then(|v| v.as_object()).ok_or_else(unavailable)?;
    let desc = s.object();
    desc.set_atom("value", value)?;
    desc.set_atom("writable", s.boolean(true))?;
    desc.set_atom("enumerable", s.boolean(false))?;
    desc.set_atom("configurable", s.boolean(true))?;
    define.call(None, &[s.global().value(), s.string(name), desc.value()])?;
    Ok(())
}

fn unavailable() -> JsError {
    JsError::Type("Web Animations are unavailable".into())
}

pub(crate) fn validate_event_animation<'s>(s: &Scope<'s>, value: Value<'s>, transition: bool) -> JsResult<()> {
    call(module(s, &page_of(s)?)?, "validateEventAnimation", &[value, s.boolean(transition)])?;
    Ok(())
}

pub(crate) fn view_runs<'s>(s: &Scope<'s>, page: &Rc<PageDom>, target: Value<'s>, runs: Value<'s>) -> JsResult<Value<'s>> {
    call(module(s, page)?, "viewRuns", &[target, runs])
}

/// This realm's module, made on first use.
fn module<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Object<'s>> {
    if let Some(module) = existing(s, page)? {
        return Ok(module);
    }
    let navigator = crate::window::navigator(s, page)?.as_object().ok_or_else(unavailable)?;
    let make = s.eval(include_str!("animations.js"), Some("pyro://internal/animations.js"), 1)?;
    let module = make.as_object().ok_or_else(unavailable)?.call(None, &[natives(s)?.value()])?;
    s.set_hidden(navigator, KEY, module)?;
    page.has_animations_module.set(true);
    module.as_object().ok_or_else(unavailable)
}

/// The module only when this realm already made it: without it, no
/// animation exists.
fn existing<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Option<Object<'s>>> {
    let navigator = crate::window::navigator(s, page)?.as_object().ok_or_else(unavailable)?;
    Ok(s.get_hidden(navigator, KEY)?.and_then(|v| v.as_object()))
}

/// HTML "update the rendering" Step 11: finishes WAAPI animations that reached their end time
/// so their `finished` promise reactions (and any `requestAnimationFrame` they schedule) run
/// before Step 14's animation frame callbacks.
pub fn flush_due_finished(s: &Scope<'_>, page: &Rc<PageDom>) {
    if let Ok(Some(module)) = existing(s, page) {
        let _ = call(module, "flushDueFinished", &[]);
    }
    crate::animation_events::flush_frame_cancels(page);
}

/// Runs `animate(currentTime, effect)` for all active `WorkletAnimation`s in this realm
/// before animation frame callbacks and rendering.
pub fn tick_worklet_animations(s: &Scope<'_>, page: &Rc<PageDom>) {
    if let Ok(Some(module)) = existing(s, page) {
        let _ = call(module, "tickWorkletAnimations", &[]);
    }
}

fn call<'s>(module: Object<'s>, name: &str, args: &[Value<'s>]) -> JsResult<Value<'s>> {
    module.get(name)?.as_object().ok_or_else(unavailable)?.call(None, args)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let natives = s.object();
    // The document timeline's clock: what `performance.now()` read when the running task
    // first asked (a timeline's time holds still within a task).
    let now = s.function("now", |s, _this, _a| {
        let page = page_of(s)?;
        Ok(s.number(page.timeline_now_ms()))
    })?;
    natives.set_atom("now", now.value())?;
    let group_fn = s.function("groupClasses", |s, _this, _a| {
        let page = page_of(s)?;
        Ok(group_classes(s, &page)?.value())
    })?;
    natives.set_atom("groupClasses", group_fn.value())?;
    let req_render = s.function("requestRenderingUpdate", |s, _this, _a| {
        if let Ok(page) = page_of(s) {
            if let Some(hooks) = page.hooks() {
                hooks.request_animation_frame();
                return Ok(s.boolean(true));
            }
            page.request_rendering_update();
        }
        Ok(s.boolean(false))
    })?;
    natives.set_atom("requestRenderingUpdate", req_render.value())?;
    // Capture the native endpoints once when constructing the transition's script object.
    // The object can outlive its run or lose its target.
    let animation_frames = s.function("animationFrames", |s, _, args| {
        let page = page_of(s)?;
        let Some(el) = crate::node::opt_node_arg(s, args.get(0), "animationFrames")? else { return Ok(s.null()) };
        let name = args.get(1).to_string()?;
        let dom = page.dom.borrow();
        let layout = page.layout();
        // (A view-transition pseudo-element's keyframes: its transition root's.)
        let pseudo = args.get(2).as_string().filter(|p| p.starts_with("::view-transition"));
        let key = pyro_dom::snapshot::render_key(el);
        let Some(steps) = layout.synced_geometry_source(&dom).and_then(|g| match &pseudo {
            Some(pseudo) => g.transition_animation_frames(key, pseudo, &name),
            None => g.css_animation_frames(key, &name),
        }) else {
            return Ok(s.null());
        };
        let mut frames = Vec::with_capacity(steps.len());
        for (offset, easing, composite, values, range) in steps {
            let mut properties = Vec::with_capacity(values.len());
            for (name, value, underlying) in values {
                properties.push(s.array(&[s.string(&name), s.string(&value), s.string(&underlying)])?.value());
            }
            frames.push(s.array(&[s.number(offset), easing.as_deref().map_or_else(|| s.null(), |v| s.string(v)),
                composite.as_deref().map_or_else(|| s.null(), |v| s.string(v)), s.array(&properties)?.value(),
                match &range { Some((name, pct)) => s.array(&[s.string(name), s.number(*pct)])?.value(), None => s.null() }])?.value());
        }
        Ok(s.array(&frames)?.value())
    })?;
    natives.set_atom("animationFrames", animation_frames.value())?;
    let endpoints = s.function("transitionFrames", |s, _, args| {
        let page = page_of(s)?;
        let id = args.get(0).to_number()? as u64;
        let mut frames = Vec::new();
        if let Some(keyframes) = page.animation_events.transition_frames(id) {
            for frame in &keyframes.frames {
                let block = pyro_dom::stylo::declarations::DeclarationBlock::parse(&frame.declarations);
                if let Some(property) = block.item(0) {
                    frames.push(s.array(&[s.number(frame.offset), s.string(&property), s.string(&block.value(&property))])?.value());
                }
            }
        }
        Ok(s.array(&frames)?.value())
    })?;
    natives.set_atom("transitionFrames", endpoints.value())?;
    let observed = std::cell::Cell::new(None);
    let flush = s.function("flushPlayback", move |s, _this, _a| {
        let page = page_of(s)?;
        crate::animation_events::before_render(&page);
        let generation = page.animation_events.generation.get();
        if observed.replace(Some(generation)) != Some(generation) {
            with_css_runs(s, &page)?;
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("flushPlayback", flush.value())?;
    // `fn` as a task of the page's event loop, `ms` from now.
    let schedule = s.function("schedule", |s, _this, a| {
        let ms = a.get(0).to_number()?;
        let callback = a.get(1);
        if callback.as_object().is_none() {
            return Err(JsError::Type("schedule: not a function".into()));
        }
        let page = page_of(s)?;
        let callback = Persistent::new(s, callback);
        let realm = s.realm().downgrade();
        let delay = crate::util::delay_from_ms(ms);
        let task: Box<dyn FnOnce()> = Box::new(move || {
            let Some(realm) = realm.upgrade() else { return };
            let Ok(s) = realm.scope() else { return };
            if page_of(&s).is_ok_and(|p| p.is_disposed()) {
                return;
            }
            let Some(f) = callback.get(&s).as_object() else { return };
            if let Err(error) = f.call(None, &[]) {
                s.report_exception(&error);
            }
        });
        if delay.is_zero() {
            page.post_task(task);
        } else {
            page.post_delayed_task(delay, task);
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("schedule", schedule.value())?;
    // A keyframe member (`backgroundColor`) to the CSS property it names
    // (`background-color`); null when the engine knows no such property. A
    // longhand only the engine has (`font-width`, `hanging-punctuation`,
    // `line-clamp`, ...) is no property here either, as it is none of
    // getComputedStyle's: Chrome lacks it, so its member is never read, and
    // feature detection by a keyframe's getter (web-animations' property tests)
    // must not find it.
    let css_name = s.function("cssName", |s, _this, a| {
        let member = a.get(0).to_string()?;
        let name = crate::css::camel_to_css(&member);
        let property = pyro_dom::stylo::is_property(&name) && crate::layout_api::chrome_computed_property(&name);
        Ok(if property { s.string(&name) } else { s.null() })
    })?;
    natives.set_atom("cssName", css_name.value())?;
    let keyframe_value = s.function("keyframeValue", |s, _, args| {
        let property = args.get(0).to_string()?;
        let value = args.get(1).to_string()?;
        Ok(pyro_dom::stylo::declarations::normalized_value(&property, &value)
            .map_or_else(|| s.null(), |v| s.string(&v)))
    })?;
    natives.set_atom("keyframeValue", keyframe_value.value())?;
    let timeline_info = s.function("timelineInfo", |s, _, args| {
        let val = args.get(0);
        if !val.is_object() {
            return Ok(s.null());
        }
        let page = page_of(s)?;
        let held = Persistent::new(s, val);
        for realm in page.sibling_realms(s) {
            let Ok(ss) = realm.scope() else { continue };
            let Ok(other) = page_of(&ss) else { continue };
            if other.is_disposed() || other.origin_key() != page.origin_key() {
                continue;
            }
            let Ok(Some(sib_mod)) = existing(&ss, &other) else { continue };
            let Ok(res) = call(sib_mod, "timelineInfo", &[held.get(&ss)]) else { continue };
            if !res.is_nullish() {
                return Ok(Persistent::new(&ss, res).get(s));
            }
        }
        Ok(s.null())
    })?;
    natives.set_atom("timelineInfo", timeline_info.value())?;
    // `computedList(el, property)`: the engine's computed value of `property` as the style system
    // writes it (a transform list as its functions: `translate(25%)`, `translateZ(0px)`, which
    // `getComputedStyle` turns into a matrix), what `commitStyles()` of an animated `transform`
    // writes (css-transforms-1 "Interpolation of transform functions"); `null` when it has none.
    let computed_list = s.function("computedList", |s, _, args| {
        let page = page_of(s)?;
        let Some(el) = crate::node::opt_node_arg(s, args.get(0), "computedList")? else { return Ok(s.null()) };
        let name = crate::util::dom_string(args.get(1))?;
        crate::animation_events::observe(&page, el);
        let (Ok(layout), Ok(dom)) = (page.layout.try_borrow(), page.dom.try_borrow()) else { return Ok(s.null()) };
        Ok(match layout.typed_computed_value(&dom, el, &name) {
            Some(v) if !v.is_empty() => s.string(&v),
            _ => s.null(),
        })
    })?;
    natives.set_atom("computedList", computed_list.value())?;
    let valid_pseudo = s.function("validViewPseudo", |s, _, args| {
        use cssparser::ToCss;
        let text = args.get(0).to_string()?;
        if text.len() > 4096 {
            return Ok(s.null());
        }
        match pyro_dom::stylo::parse_pseudo_arg(&text) {
            pyro_dom::stylo::PseudoArg::Pseudo(pseudo) => Ok(s.string(&pseudo.to_css_string())),
            _ => Ok(s.null()),
        }
    })?;
    natives.set_atom("validViewPseudo", valid_pseudo.value())?;
    // `fireCssEvent(id, type)`: the animation event of a scroll-driven CSS animation whose phase
    // changed with the scroll position (animations.js `sendCssEvents`).
    let fire_css_event = s.function("fireCssEvent", |s, _this, a| {
        let Ok(page) = page_of(s) else { return Ok(s.undefined()) };
        let id = a.get(0).to_number()? as u64;
        let ty = a.get(1).to_string()?;
        let ty = match ty.as_str() {
            "animationstart" => "animationstart",
            "animationiteration" => "animationiteration",
            "animationend" => "animationend",
            "transitionstart" => "transitionstart",
            "transitionend" => "transitionend",
            _ => return Ok(s.undefined()),
        };
        crate::animation_events::fire_driven_event(&page, id, ty);
        Ok(s.undefined())
    })?;
    natives.set_atom("fireCssEvent", fire_css_event.value())?;
    let in_skipped_contents = s.function("inSkippedContents", |s, _this, a| {
        let Ok(page) = page_of(s) else { return Ok(s.boolean(false)) };
        let Some(node) = crate::node::opt_node_arg(s, a.get(0), "inSkippedContents")? else {
            return Ok(s.boolean(false));
        };
        let skipped = page.dom.try_borrow().is_ok_and(|dom| {
            dom.is_alive(node)
                && dom.is_connected(node).unwrap_or(false)
                && page.try_layout().is_some_and(|l| l.style().in_ancestors_skipped_contents(&dom, node))
        });
        Ok(s.boolean(skipped))
    })?;
    natives.set_atom("inSkippedContents", in_skipped_contents.value())?;
    // `report(key, state)`: an Animation object's state after a change, for
    // the values sampled into the cascade (animation_frame.rs); `state` null
    // once it has no effect.
    let report = s.function("report", |s, _this, a| {
        // A page going away has nothing left to sample.
        let Ok(page) = page_of(s) else { return Ok(s.undefined()) };
        let key = a.get(0).to_number()? as u64;
        let target_node = match a.get(1).as_object() {
            Some(o) => o.get_index(0).ok().and_then(|v| s.unwrap::<crate::node::Node>(v)),
            None => a.opt(2).and_then(|v| s.unwrap::<crate::node::Node>(v)),
        };
        let target_page = target_node.map(|n| n.page().clone()).unwrap_or(page);
        let state = match a.get(1).as_object() {
            Some(o) => Some(reported(s, o)?),
            None => None,
        };
        crate::animation_frame::report(&target_page, key, state);
        Ok(s.undefined())
    })?;
    natives.set_atom("report", report.value())?;
    // A page-wide key for `report` (realms of one page share the engine).
    let report_key = s.function("reportKey", |s, _this, _a| {
        let key = page_of(s).map_or(0, |page| page.animation_events.next_report_key());
        Ok(s.number(key as f64))
    })?;
    natives.set_atom("reportKey", report_key.value())?;
    // `timelineState(source, subject, axis, insetStartKind, insetStart, insetEndKind, insetEnd)`: a
    // script ScrollTimeline's (`subject` null) or ViewTimeline's `[offset, start, end, source]` now
    // (`source` the scroll container, null for the viewport), or null when inactive.
    let timeline_state = s.function("timelineState", |s, _this, a| {
        let page = page_of(s)?;
        let source = crate::node::opt_node_arg(s, a.get(0), "source")?;
        let subject = crate::node::opt_node_arg(s, a.get(1), "subject")?;
        let axis = a.get(2).to_number()? as u8;
        let inset = [
            (a.get(3).to_number()? as u8, a.get(4).to_number()?),
            (a.get(5).to_number()? as u8, a.get(6).to_number()?),
        ];
        // (2 `::before`, 3 `::after`: the subject's pseudo-element.)
        let pseudo = if a.len() > 7 { a.get(7).to_number()? as u8 } else { 0 };
        let state = {
            let dom = page.dom.borrow();
            let layout = page.layout();
            let Some(geometry) = layout.synced_geometry_source(&dom) else { return Ok(s.null()) };
            // (A frame's time without a frame: the scroll offsets of now, after syncing the mirror.)
            layout.push_scroll_if_due(page.timeline_now_ms());
            let key = |id: pyro_dom::NodeId| pyro_dom::snapshot::render_key(id);
            let state = geometry.timeline_state(source.map(key), subject.map(key), pseudo, axis, inset);
            state.map(|(offset, start, end, src, contain, size, max)| {
                (offset, start, end, src.and_then(|k| pyro_dom::geometry::node_of(&dom, k)), contain, size, max)
            })
        };
        let Some((offset, start, end, src, contain, size, max)) = state else { return Ok(s.null()) };
        let src = crate::node::node_value(s, &page, src)?;
        Ok(s.array(&[
            s.number(offset),
            s.number(start),
            s.number(end),
            src,
            s.number(contain.0),
            s.number(contain.1),
            s.number(size),
            s.number(max),
        ])?
        .value())
    })?;
    natives.set_atom("timelineState", timeline_state.value())?;
    let element_zoom = s.function("elementZoom", |s, _this, a| {
        let page = page_of(s)?;
        let Some(el) = crate::node::opt_node_arg(s, a.get(0), "target")? else {
            return Ok(s.number(1.0));
        };
        let dom = page.dom.borrow();
        let zoom = page
            .layout()
            .style()
            .stylo_style(&dom, el)
            .map_or(1.0, |st| f64::from(st.effective_zoom.value()));
        Ok(s.number(zoom))
    })?;
    natives.set_atom("elementZoom", element_zoom.value())?;
    let named_timeline = s.function("namedTimeline", |s, _this, a| {
        let page = page_of(s)?;
        let Some(target) = crate::node::opt_node_arg(s, a.get(0), "target")? else {
            return Ok(s.null());
        };
        let pseudo = a.get(1).to_number().unwrap_or(0.0) as u8;
        let name = a.get(2).to_string()?;
        let resolved = {
            let dom = page.dom.borrow();
            let layout = page.layout();
            let _ = layout.synced_geometry_source(&dom);
            layout.style().named_timeline(target, pseudo, &name).and_then(|(key, decl_pseudo, is_scroll, axis, inset)| {
                let decl_node = pyro_dom::geometry::node_of(&dom, key)?;
                Some((decl_node, decl_pseudo, is_scroll, axis, inset))
            })
        };
        let Some((decl_node, decl_pseudo, is_scroll, axis, inset)) = resolved else {
            return Ok(s.null());
        };
        let el = crate::node::node_value(s, &page, Some(decl_node))?;
        let pseudo_val = match decl_pseudo {
            2 => s.string("::before"),
            3 => s.string("::after"),
            _ => s.null(),
        };
        Ok(s.array(&[
            el,
            pseudo_val,
            s.boolean(is_scroll),
            s.string(&axis),
            s.string(&inset),
        ])?
        .value())
    })?;
    natives.set_atom("namedTimeline", named_timeline.value())?;
    // `pushScroll()`: scroll timelines take the scroll position of now (after a frame passed).
    let push_scroll = s.function("pushScroll", |s, _this, _a| {
        let page = page_of(s)?;
        if let Some(layout) = page.try_layout() {
            layout.push_scroll();
            layout.set_scroll_pushed_at(page.timeline_now_ms());
            layout.bump_timeline_epoch();
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("pushScroll", push_scroll.value())?;
    let timeline_epoch = s.function("timelineEpoch", |s, _this, _a| {
        let page = page_of(s)?;
        let epoch = page.try_layout().map_or(0, |layout| {
            layout.push_scroll_if_due(page.timeline_now_ms());
            layout.timeline_epoch()
        });
        Ok(s.number(epoch as f64))
    })?;
    natives.set_atom("timelineEpoch", timeline_epoch.value())?;
    let tick_worklet = s.function("tickWorkletAnimator", |s, _this, a| {
        let page = page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let name = a.get(1).to_string()?;
        let options_json = if a.get(2).is_nullish() { String::new() } else { a.get(2).to_string()? };
        let current_time = a.get(3).to_number()?;
        let timings_json = a.get(4).to_string()?;
        crate::animation_worklet::tick_instance(s, &page, id, &name, &options_json, current_time, &timings_json)
    })?;
    natives.set_atom("tickWorkletAnimator", tick_worklet.value())?;
    let destroy_worklet = s.function("destroyWorkletAnimator", |s, _this, a| {
        if let Ok(page) = page_of(s) {
            let id = a.get(0).to_number()? as u64;
            crate::animation_worklet::destroy_instance(&page, id);
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("destroyWorkletAnimator", destroy_worklet.value())?;
    let has_worklet_animator = s.function("hasWorkletAnimator", |s, _this, a| {
        let name = a.get(0).to_string()?;
        let ok = page_of(s).is_ok_and(|page| crate::animation_worklet::has_animator(&page, &name));
        Ok(s.boolean(ok))
    })?;
    natives.set_atom("hasWorkletAnimator", has_worklet_animator.value())?;
    let has_browsing_context = s.function("hasBrowsingContext", |s, _this, args| {
        let Some(id) = crate::node::opt_node_arg(s, args.get(0), "hasBrowsingContext")? else {
            return Ok(s.boolean(false));
        };
        let page = page_of(s)?;
        if !page.is_fully_active() {
            return Ok(s.boolean(false));
        }
        let dom = page.dom.borrow();
        let owner = dom.owner_document(id).ok().flatten().unwrap_or(id);
        Ok(s.boolean(owner == page.document()))
    })?;
    natives.set_atom("hasBrowsingContext", has_browsing_context.value())?;
    let physical_properties = s.function("physicalProperties", |s, _this, args| {
        let prop = args.get(0).to_string()?;
        let wm = args.get(1).as_string();
        let dir = args.get(2).as_string();
        let list: Vec<Value<'_>> = pyro_dom::stylo::declarations::physical_longhands(
            &prop,
            wm.as_deref().unwrap_or("horizontal-tb"),
            dir.as_deref().unwrap_or("ltr"),
        )
        .into_iter()
        .map(|p| s.string(&p))
        .collect();
        Ok(s.array(&list)?.value())
    })?;
    natives.set_atom("physicalProperties", physical_properties.value())?;
    let keyframe_priority = s.function("keyframePriority", |s, _this, args| {
        let prop = args.get(0).to_string()?;
        Ok(s.number(pyro_dom::stylo::declarations::keyframe_priority(&prop) as f64))
    })?;
    natives.set_atom("keyframePriority", keyframe_priority.value())?;
    Ok(natives)
}

/// `report`'s state: `[target, cssId (-1: none), keyframes, startTime,
/// holdTime, playbackRate, timeline origin, delay, endDelay, fill,
/// iterationStart, iterations, duration, direction, easing, composite, gone
/// (1: shows nothing), pseudo-element, scroll timeline, keyframes replaced (1: script replaced a
/// CSS run's own keyframes), iteration composite (1: `accumulate`)]`, keyframes as `[offset, easing, composite, declarations]` each.
fn reported(s: &Scope<'_>, o: Object<'_>) -> JsResult<crate::animation_frame::ReportedState> {
    let at = |i: u32| o.get_index(i);
    let num = |i: u32| -> JsResult<f64> { at(i)?.to_number() };
    let opt = |i: u32| -> JsResult<Option<f64>> {
        let v = at(i)?;
        if v.is_nullish() {
            Ok(None)
        } else {
            v.to_number().map(Some)
        }
    };
    let text = |v: Value<'_>| -> JsResult<Option<String>> {
        if v.is_nullish() {
            Ok(None)
        } else {
            v.to_string().map(Some)
        }
    };
    let el = crate::node::opt_node_arg(s, at(0)?, "report")?;
    let css = num(1)?;
    let mut frames = Vec::new();
    if let Some(list) = at(2)?.as_object() {
        let len = list.get("length")?.to_number()? as u32;
        for i in 0..len {
            let Some(f) = list.get_index(i)?.as_object() else { continue };
            frames.push((
                f.get_index(0)?.to_number()?,
                text(f.get_index(1)?)?,
                text(f.get_index(2)?)?,
                f.get_index(3)?.to_string()?,
            ));
        }
    }
    let timing = crate::animation_frame::ReportedState::timing(
        num(7)?,
        num(8)?,
        &at(9)?.to_string()?,
        num(10)?,
        num(11)?,
        num(12)?,
        &at(13)?.to_string()?,
    );
    Ok(crate::animation_frame::ReportedState {
        el,
        css: (css >= 0.0).then_some(css as u64),
        keyframes: crate::animation_frame::keyframes(frames),
        start: opt(3)?,
        hold: opt(4)?,
        rate: num(5)?,
        origin: opt(6)?,
        timing,
        easing: text(at(14)?)?.map(|e| std::sync::Arc::from(e.as_str())),
        composite: pyro_dom::animation::Composite::parse(&at(15)?.to_string()?).unwrap_or_default(),
        gone: num(16)? != 0.0,
        pseudo: crate::animation_frame::Pseudo::from_code(num(17)?),
        scroll: match at(18)?.as_object() {
            None => None,
            Some(r) => {
                let n = |i: u32| -> JsResult<f64> { r.get_index(i)?.to_number() };
                Some(crate::animation_frame::ScrollRef {
                    source: crate::node::opt_node_arg(s, r.get_index(0)?, "report")?,
                    subject: crate::node::opt_node_arg(s, r.get_index(1)?, "report")?,
                    axis: n(2)? as u8,
                    inset: [(n(3)? as u8, n(4)?), (n(5)? as u8, n(6)?)],
                    inactive: n(7)? != 0.0,
                    pseudo: if r.get_index(8)?.is_undefined() { 0 } else { n(8)? as u8 },
                })
            }
        },
        replaced_keyframes: !at(19)?.is_nullish() && num(19)? != 0.0,
        iteration_accumulate: !at(20)?.is_nullish() && num(20)? != 0.0,
    })
}

/// `Element.animate(keyframes, options)`.
pub(crate) fn animate<'s>(s: &Scope<'s>, page: &Rc<PageDom>, el: Value<'s>, a: &Args<'s>) -> JsResult<Value<'s>> {
    let module = module(s, page)?;
    call(module, "animate", &[el, a.get(0), a.get(1)])
}

/// pyro: in a task, hands the page's module (when it has one) the CSS runs again: a run script
/// controls changed, and its object takes the CSS properties script did not override.
/// `create`: made when the realm has none (an animation with a trigger needs its object).
pub(crate) fn push_css_runs(page: &Rc<PageDom>, create: bool) {
    if !create && !page.has_animations_module.get() {
        return;
    }
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        let Some(page) = weak.upgrade().filter(|p| !p.is_disposed()) else { return };
        if !create && !page.has_animations_module.get() {
            return;
        }
        let Some(realm) = page.main_world_realm() else { return };
        if !create && realm.is_deferred() {
            return;
        }
        let Ok(s) = realm.scope() else { return };
        if create || matches!(existing(&s, &page), Ok(Some(_))) {
            if let Err(error) = with_css_runs(&s, &page) {
                s.report_exception(&error);
            }
        }
    }));
}

pub(crate) fn sync_css_runs_now(page: &Rc<PageDom>) {
    if page.is_disposed() || page.scripting_disabled() || !page.has_animations_module.get() {
        return;
    }
    let Some(realm) = page.main_world_realm() else { return };
    if realm.is_deferred() {
        return;
    }
    let Ok(s) = realm.scope() else { return };
    if matches!(existing(&s, page), Ok(Some(_))) {
        if let Err(error) = with_css_runs(&s, page) {
            s.report_exception(&error);
        }
    }
}

/// Hands this realm's module the CSS animations and transitions the engine
/// keeps; `None` when there are none and the module was never made.
fn with_css_runs<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Option<Object<'s>>> {
    let runs = crate::animation_events::runs(page);
    let module = match existing(s, page)? {
        Some(module) => module,
        None if runs.is_empty() => return Ok(None),
        None => module(s, page)?,
    };
    let mut list = Vec::with_capacity(runs.len());
    for run in runs {
        let target = crate::node::wrap_node(s, page, run.el)?.value();
        list.push(
            s.array(&[
                s.number(run.id as f64),
                target,
                s.boolean(run.transition),
                s.string(&run.name),
                s.number(run.start_ms),
                s.number(run.delay_ms),
                s.number(run.duration_ms),
                s.number(run.iterations),
                s.string(&run.direction),
                s.string(&run.fill),
                s.string(&run.easing),
                run.paused_at.map_or_else(|| s.null(), |t| s.number(t)),
                match run.pseudo {
                    None => s.null(),
                    Some(pyro_dom::style::PseudoElement::Before) => s.string("::before"),
                    Some(pyro_dom::style::PseudoElement::After) => s.string("::after"),
                    Some(pyro_dom::style::PseudoElement::Marker) => s.string("::marker"),
                    Some(pyro_dom::style::PseudoElement::PickerSelect) => s.string("::picker(select)"),
                    Some(pyro_dom::style::PseudoElement::Backdrop) => s.string("::backdrop"),
                    Some(pyro_dom::style::PseudoElement::FirstLetter) => s.string("::first-letter"),
                    Some(pyro_dom::style::PseudoElement::FirstLine) => s.string("::first-line"),
                },
                match &run.timeline {
                    Some((text, start, end)) => s.array(&[s.string(text), s.string(start), s.string(end)])?.value(),
                    None => s.null(),
                },
                match &run.trigger {
                    Some((actions, resolved, paused)) => {
                        let (source, decl) = match resolved {
                            Some((source, decl)) => {
                                let items: Vec<_> = decl.iter().map(|item| s.string(item)).collect();
                                (crate::node::wrap_node(s, page, *source)?.value(), s.array(&items)?.value())
                            }
                            None => (s.null(), s.null()),
                        };
                        s.array(&[s.string(actions), source, decl, s.boolean(*paused)])?.value()
                    }
                    None => s.null(),
                },
                s.string(&run.keyframe_easing),
                s.number(run.generation as f64),
                s.string(&run.composition),
            ])?
            .value(),
        );
    }
    call(module, "cssSync", &[s.array(&list)?.value()])?;
    Ok(Some(module))
}

fn collect_sibling_animations<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    method: &str,
    args: &[Value<'s>],
    out: &mut Vec<Value<'s>>,
) -> JsResult<()> {
    let held_args: Vec<Persistent> = args.iter().map(|v| Persistent::new(s, *v)).collect();
    for realm in page.sibling_realms(s) {
        let Ok(ss) = realm.scope() else { continue };
        let Ok(other) = page_of(&ss) else { continue };
        if other.is_disposed() || other.origin_key() != page.origin_key() {
            continue;
        }
        let Ok(Some(sib_mod)) = with_css_runs(&ss, &other) else { continue };
        let sib_args: Vec<Value<'_>> = held_args.iter().map(|p| p.get(&ss)).collect();
        let Ok(res) = call(sib_mod, method, &sib_args) else { continue };
        let Some(arr) = res.as_object() else { continue };
        let len = arr.get_atom("length")?.to_number().unwrap_or(0.0) as u32;
        for i in 0..len {
            let item = arr.get_index(i)?;
            out.push(Persistent::new(&ss, item).get(s));
        }
    }
    Ok(())
}

/// `Element.getAnimations(options)`.
pub(crate) fn element_animations<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: Value<'s>,
    a: &Args<'s>,
) -> JsResult<Value<'s>> {
    let mut out = Vec::new();
    let opt = a.get(0);
    crate::view_transition::sync_all_if_active(s, page);
    if let Some(module) = with_css_runs(s, page)? {
        let res = call(module, "elementAnimations", &[el, opt])?;
        if let Some(arr) = res.as_object() {
            let len = arr.get_atom("length")?.to_number().unwrap_or(0.0) as u32;
            for i in 0..len {
                out.push(arr.get_index(i)?);
            }
        }
    }
    collect_sibling_animations(s, page, "elementAnimations", &[el, opt], &mut out)?;
    Ok(s.array(&out)?.value())
}

/// `Document.getAnimations()` and `ShadowRoot.getAnimations()`.
pub(crate) fn root_animations<'s>(s: &Scope<'s>, page: &Rc<PageDom>, root: Value<'s>) -> JsResult<Value<'s>> {
    let mut out = Vec::new();
    crate::view_transition::sync_all_if_active(s, page);
    if let Some(module) = with_css_runs(s, page)? {
        let res = call(module, "rootAnimations", &[root])?;
        if let Some(arr) = res.as_object() {
            let len = arr.get_atom("length")?.to_number().unwrap_or(0.0) as u32;
            for i in 0..len {
                out.push(arr.get_index(i)?);
            }
        }
    }
    collect_sibling_animations(s, page, "rootAnimations", &[root], &mut out)?;
    Ok(s.array(&out)?.value())
}

/// The `CSSAnimation`/`CSSTransition` of the engine's run `id` (the `animation` of the events the
/// UA fires), after the module took the current runs; null when there is no such run any more.
pub(crate) fn run_object<'s>(s: &Scope<'s>, id: u64) -> JsResult<Value<'s>> {
    let page = page_of(s)?;
    match with_css_runs(s, &page)? {
        Some(module) => call(module, "cssObject", &[s.number(id as f64)]),
        None => Ok(s.null()),
    }
}

/// Settles pending JS animation promises (`ready`/`finished`) before firing a CSS event.
pub(crate) fn before_css_event(page: &Rc<PageDom>, id: u64, ty: &str) {
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(s) = realm.scope() else { return };
    if let Ok(Some(module)) = existing(&s, page) {
        if let Err(error) = call(module, "beforeCssEvent", &[s.number(id as f64), s.string(ty)]) {
            s.report_exception(&error);
        }
    }
}

/// `document.timeline`: the realm's default document timeline.
pub(crate) fn timeline<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    call(module(s, page)?, "timeline", &[])
}

/// `Document.prototype.timeline`: active realm timeline for the browsing context's active
/// document, or a per-Document inactive `DocumentTimeline` otherwise.
pub(crate) fn timeline_for<'s>(s: &Scope<'s>, n: &crate::node::NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    if n.id == page.document() && page.is_fully_active() {
        return timeline(s, &page);
    }
    let doc_obj = crate::node::wrap_node(s, &page, n.id)?;
    if let Some(tl) = s.get_hidden(doc_obj, "lpDocTimeline")? {
        return Ok(tl);
    }
    let tl = call(module(s, &page)?, "inactiveTimeline", &[])?;
    s.set_hidden(doc_obj, "lpDocTimeline", tl)?;
    Ok(tl)
}
