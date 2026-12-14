//! Interest invokers: `interestfor` on a button, a link or an area
//! (https://open-ui.org/components/interest-invokers.explainer/, WPT html/semantics/interestfor).
//!
//! An invoker "has interest" in its target while the pointer is over, or keyboard focus is in,
//! the invoker or the target (or what a nested invoker of theirs reaches). Gaining it fires a
//! cancelable `interest` event at the target before any state changes, then shows the target
//! when it is a popover; losing it fires `loseinterest` (canceling keeps the interest) and
//! hides a popover the interest opened. `interest-delay-start`/`-end` postpone both; the lose
//! interest hotkey (Escape) and closing the target popover lose it at once. `:interest-source`
//! and `:interest-target` match meanwhile (`Dom::set_interest`).
//!
//! Nothing here runs for a page without `interestfor`: the hover and focus hooks look at the
//! attribute of the entered elements only, and the state is empty. Timers exist only while a
//! delayed gain or loss is pending (one one-shot task each), so an idle page stays idle.

use std::rc::Rc;
use std::time::Duration;

use pyro_dom::{Dom, NodeId};
use rustc_hash::FxHashSet;

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;

/// What `interest-delay-start`/`-end: normal` mean: Chrome 158 (headless, hover and focus alike)
/// fires `interest` 250 ms after the pointer enters and `loseinterest` 150 ms after it leaves.
const DEFAULT_START_MS: f64 = 250.0;
const DEFAULT_END_MS: f64 = 150.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Hover,
    Focus,
}

/// An invoker that has interest, and what keeps it.
#[derive(Clone)]
struct Active {
    invoker: NodeId,
    target: NodeId,
    /// Kept by the pointer (`hover`) or keyboard focus (`focus`); with neither, a loss is pending.
    hover: bool,
    focus: bool,
    /// The interest showed the target popover (so losing it hides it again).
    opened: bool,
}

/// A delayed gain (`show`) or loss, run by the task `token` names.
struct Pending {
    invoker: NodeId,
    target: Option<NodeId>,
    show: bool,
    trigger: Trigger,
    token: u64,
}

/// Per-page interest state (`PageDom::interest`).
#[derive(Default)]
pub(crate) struct InterestState {
    active: Vec<Active>,
    pending: Vec<Pending>,
    seq: u64,
    /// Invokers that lost interest at once (the hotkey, the target popover closing) while focus
    /// was in them: focus must leave them before they can gain interest by focus again, or
    /// Escape returning focus to the invoker would reopen the popover.
    suppressed: Vec<NodeId>,
    /// A pointer press is moving focus now: that focus is a click, not interest.
    pointer_focus: bool,
}

/// Runs `f`, a pointer press focusing an element.
pub(crate) fn pointer_focus<R>(page: &Rc<PageDom>, f: impl FnOnce(&Rc<PageDom>) -> R) -> R {
    let previous = std::mem::replace(&mut page.interest.borrow_mut().pointer_focus, true);
    let r = f(page);
    page.interest.borrow_mut().pointer_focus = previous;
    r
}

// ----- helpers ---------------------------------------------------------------

/// The element `el`'s `interestfor` names, when `el` is an interest invoker now: a button that is
/// not disabled, or a link or area with an `href` (SVG `a` too), connected.
fn implicit_submenu_target(dom: &Dom, el: NodeId) -> Option<NodeId> {
    let e = dom.element(el).ok()?;
    if !e.is_html() || &*e.name.local != "menuitem" || dom.is_disabled(el).unwrap_or(true) {
        return None;
    }
    let submenu = dom.parent_element(el).ok().flatten().filter(|&p| {
        dom.element(p).is_ok_and(|pe| pe.is_html() && &*pe.name.local == "submenu")
    })?;
    dom.children(submenu).ok()?.find(|&c| {
        dom.element(c).is_ok_and(|ce| ce.is_html() && &*ce.name.local == "menulist")
    })
}

fn menubar_allows_implicit_hover(dom: &Dom, el: NodeId) -> bool {
    if has_attr(dom, el) {
        return true;
    }
    let Some(submenu) = dom.parent_element(el).ok().flatten() else { return false };
    let Some(parent) = dom.parent_element(submenu).ok().flatten() else { return false };
    if !dom.element(parent).is_ok_and(|pe| pe.is_html() && &*pe.name.local == "menubar") {
        return true;
    }
    // Directly under a `<menubar>`, implicit hover only opens a submenu when another submenu
    // in that `<menubar>` is already showing.
    dom.children(parent).ok().is_some_and(|mut ch| {
        ch.any(|c| {
            dom.element(c).is_ok_and(|ce| ce.is_html() && &*ce.name.local == "submenu")
                && dom.children(c).ok().is_some_and(|mut sc| {
                    sc.any(|m| {
                        dom.element(m).is_ok_and(|me| me.is_html() && &*me.name.local == "menulist")
                            && dom.is_popover_showing(m)
                    })
                })
        })
    })
}

fn invoker_target(dom: &Dom, el: NodeId) -> Option<NodeId> {
    let e = dom.element(el).ok()?;
    let valid = if e.is_html() {
        match &*e.name.local {
            "button" | "menuitem" => !dom.is_disabled(el).unwrap_or(true),
            "a" | "area" => dom.has_attribute(el, "href").unwrap_or(false),
            _ => false,
        }
    } else {
        &*e.name.ns == "http://www.w3.org/2000/svg" && &*e.name.local == "a" && dom.has_attribute(el, "href").unwrap_or(false)
    };
    if !valid || !dom.is_connected(el).unwrap_or(false) {
        return None;
    }
    if let Some(target) = dom.interest_for_element(el).ok().flatten() {
        let target = dom.resolve_reference_target(target).ok().flatten()?;
        return (target != el).then_some(target);
    }
    implicit_submenu_target(dom, el)
}

fn has_attr(dom: &Dom, el: NodeId) -> bool {
    dom.element(el).ok().is_some_and(|e| e.attr("interestfor").is_some())
}

fn is_candidate_invoker(dom: &Dom, el: NodeId) -> bool {
    has_attr(dom, el) || implicit_submenu_target(dom, el).is_some()
}

/// `n` and its flat-tree ancestor elements, innermost first.
fn flat_chain(dom: &Dom, n: NodeId) -> Vec<NodeId> {
    let mut out = vec![n];
    let mut cur = n;
    while let Some(p) = crate::input::flat_parent_element(dom, cur) {
        out.push(p);
        cur = p;
    }
    out
}

/// The active invokers that something at `from` keeps interested: those with `from` inside them
/// or inside their target, and, since an invoker inside such a target is part of it, those the
/// ancestors of a kept invoker reach in turn (a nested invoker's interest keeps the outer one).
fn kept_by(dom: &Dom, active: &[Active], from: Option<NodeId>) -> Vec<NodeId> {
    let Some(from) = from else { return Vec::new() };
    let mut chain: FxHashSet<NodeId> = flat_chain(dom, from).into_iter().collect();
    let mut kept: Vec<NodeId> = Vec::new();
    loop {
        let mut grew = false;
        for a in active {
            if !kept.contains(&a.invoker) && (chain.contains(&a.invoker) || chain.contains(&a.target)) {
                kept.push(a.invoker);
                chain.extend(flat_chain(dom, a.invoker));
                grew = true;
            }
        }
        if !grew {
            return kept;
        }
    }
}

/// `1.5s`, `250ms` (computed values serialize in seconds) in milliseconds.
fn parse_time_ms(v: &str) -> Option<f64> {
    let v = v.trim();
    if let Some(n) = v.strip_suffix("ms") {
        return n.trim().parse::<f64>().ok();
    }
    v.strip_suffix('s')?.trim().parse::<f64>().ok().map(|s| s * 1000.0)
}

/// The invoker's computed `interest-delay-start` (`start`) or `-end`.
fn delay_of(page: &Rc<PageDom>, invoker: NodeId, start: bool) -> Duration {
    let name = if start { "interest-delay-start" } else { "interest-delay-end" };
    let value = page.layout().computed_style_value(&page.dom.borrow(), invoker, name);
    let ms = parse_time_ms(&value).unwrap_or(if start { DEFAULT_START_MS } else { DEFAULT_END_MS });
    Duration::from_micros((ms.max(0.0) * 1000.0) as u64)
}

/// Fires the trusted, composed, non-bubbling `InterestEvent` `ty` at `target` with
/// `source` the invoker. False when a listener canceled it.
fn fire_interest(page: &Rc<PageDom>, ty: &str, target: NodeId, source: NodeId) -> bool {
    fire_interest_with(page, ty, target, source, true)
}

fn fire_interest_with(page: &Rc<PageDom>, ty: &str, target: NodeId, source: NodeId, cancelable: bool) -> bool {
    if crate::target::unheard(page, ty) {
        return true;
    }
    let (key, source) = {
        let dom = page.dom.borrow();
        (dom.node_key(target), dom.node_key(source))
    };
    let Some(key) = key else { return true };
    let ev = EventCore::trusted(page, EventInterface::InterestEvent, ty, false, cancelable);
    ev.state.borrow_mut().composed = true;
    ev.fields.borrow_mut().submitter = source;
    crate::target::fire(page, key, &ev) || !cancelable
}

/// Drops the interest records of `el`'s invoker whose element left the document.
fn prune(page: &Rc<PageDom>) {
    let mut st = page.interest.borrow_mut();
    if st.active.is_empty() {
        return;
    }
    let dom = page.dom.borrow();
    st.active.retain(|a| dom.interest_target_of(a.invoker).is_some());
}

// ----- gaining ---------------------------------------------------------------

/// `invoker` was entered by the pointer or by focus: it gains interest after its start delay.
fn gain(page: &Rc<PageDom>, invoker: NodeId, trigger: Trigger) {
    {
        let mut st = page.interest.borrow_mut();
        if trigger == Trigger::Focus && st.suppressed.contains(&invoker) {
            return;
        }
        if let Some(a) = st.active.iter_mut().find(|a| a.invoker == invoker) {
            match trigger {
                Trigger::Hover => a.hover = true,
                Trigger::Focus => a.focus = true,
            }
            // Interest regained before a pending loss ran.
            st.pending.retain(|p| p.show || p.invoker != invoker);
            return;
        }
        if st.pending.iter().any(|p| p.show && p.invoker == invoker && p.trigger == trigger) {
            return;
        }
    }
    let delay = delay_of(page, invoker, true);
    if delay.is_zero() {
        show(page, invoker, trigger);
    } else {
        schedule(page, invoker, true, trigger, delay);
    }
}

/// The invoker gains interest: `interest` at the target first (it sees neither the pseudo-classes
/// nor an open popover), then the state, then the popover.
fn show(page: &Rc<PageDom>, invoker: NodeId, trigger: Trigger) {
    let target = invoker_target(&page.dom.borrow(), invoker);
    let Some(target) = target else { return };
    // If another invoker currently has interest in the same target, it loses interest first.
    let prev_invokers: Vec<NodeId> = page
        .interest
        .borrow()
        .active
        .iter()
        .filter(|a| a.target == target && a.invoker != invoker)
        .map(|a| a.invoker)
        .collect();
    for prev in prev_invokers {
        let _ = lose(page, prev, false);
    }
    if invoker_target(&page.dom.borrow(), invoker) != Some(target) {
        return;
    }
    if !fire_interest(page, "interest", target, invoker) {
        return;
    }
    // Listeners may have changed the invoker or its target.
    let (still, popover) = {
        let dom = page.dom.borrow();
        let popover = crate::popover::is_popover(&dom, target) && !dom.is_popover_showing(target);
        (invoker_target(&dom, invoker) == Some(target), popover)
    };
    if !still {
        return;
    }
    {
        let mut st = page.interest.borrow_mut();
        st.active.retain(|a| a.invoker != invoker);
        st.active.push(Active {
            invoker,
            target,
            hover: trigger == Trigger::Hover,
            focus: trigger == Trigger::Focus,
            opened: false,
        });
        st.pending.retain(|p| p.invoker != invoker);
    }
    let _ = page.dom.borrow_mut().set_interest(invoker, Some(target));
    if popover {
        // The invoker is the popover's invoker: a popover shown from inside another stays nested
        // in it, and sequential focus navigation visits it after the invoker.
        let _ = crate::popover::show_popover(page, target, false, Some(invoker));
        let opened = page.dom.borrow().is_popover_showing(target);
        if let Some(a) = page.interest.borrow_mut().active.iter_mut().find(|a| a.invoker == invoker) {
            a.opened = opened;
        }
    }
}

/// Touch tap on an invoker's `::interest-button` pseudo-element: gains interest if not already
/// active and sets `::interest-button` as the target popover's implicit anchor (including moving
/// the anchor when the popover is already open).
pub(crate) fn touch_tap_interest_button(page: &Rc<PageDom>, invoker: NodeId) {
    let target = invoker_target(&page.dom.borrow(), invoker);
    let Some(target) = target else { return };
    let already_active = page
        .interest
        .borrow()
        .active
        .iter()
        .any(|a| a.invoker == invoker && a.target == target);
    if !already_active {
        if !fire_interest(page, "interest", target, invoker) {
            return;
        }
        if invoker_target(&page.dom.borrow(), invoker) != Some(target) {
            return;
        }
        {
            let mut st = page.interest.borrow_mut();
            st.active.retain(|a| a.invoker != invoker);
            st.active.push(Active {
                invoker,
                target,
                hover: false,
                focus: false,
                opened: false,
            });
            st.pending.retain(|p| p.invoker != invoker);
        }
        let _ = page.dom.borrow_mut().set_interest(invoker, Some(target));
    }
    let is_popover = crate::popover::is_popover(&page.dom.borrow(), target);
    if is_popover {
        if !page.dom.borrow().is_popover_showing(target) {
            let _ = crate::popover::show_popover(page, target, false, Some(invoker));
            let opened = page.dom.borrow().is_popover_showing(target);
            if opened {
                page.dom.borrow_mut().set_popover_interest_button_anchor(target, true);
            }
            if let Some(a) = page.interest.borrow_mut().active.iter_mut().find(|a| a.invoker == invoker) {
                a.opened = opened;
            }
        } else {
            let mut dom = page.dom.borrow_mut();
            dom.set_popover_invoker(target, Some(invoker));
            dom.set_popover_interest_button_anchor(target, true);
        }
    }
}

// ----- losing ----------------------------------------------------------------

/// The invoker loses interest: `loseinterest` at the target (a listener canceling it keeps the
/// interest; false then), then the state, then the popover the interest opened.
fn lose(page: &Rc<PageDom>, invoker: NodeId, focus_previous: bool) -> bool {
    lose_with(page, invoker, focus_previous, true)
}

fn lose_with(page: &Rc<PageDom>, invoker: NodeId, focus_previous: bool, cancelable: bool) -> bool {
    let found = page.interest.borrow().active.iter().find(|a| a.invoker == invoker).cloned();
    let Some(a) = found else { return true };
    let valid = invoker_target(&page.dom.borrow(), invoker) == Some(a.target);
    if valid && !fire_interest_with(page, "loseinterest", a.target, invoker, cancelable) {
        return false;
    }
    let a = {
        let mut st = page.interest.borrow_mut();
        st.pending.retain(|p| p.invoker != invoker);
        match st.active.iter().position(|x| x.invoker == invoker) {
            Some(i) => st.active.remove(i),
            None => return true,
        }
    };
    let _ = page.dom.borrow_mut().set_interest(invoker, None);
    let shared = page.interest.borrow().active.iter().any(|x| x.target == a.target);
    if a.opened && !shared && page.dom.borrow().is_popover_showing(a.target) {
        let _ = crate::popover::hide_popover(page, a.target, focus_previous, true, false, Some(invoker));
    }
    true
}

/// A loss with its end delay: at once without one.
fn schedule_loss(page: &Rc<PageDom>, invoker: NodeId) {
    let delay = delay_of(page, invoker, false);
    if delay.is_zero() {
        lose(page, invoker, false);
    } else if !page.interest.borrow().pending.iter().any(|p| !p.show && p.invoker == invoker) {
        schedule(page, invoker, false, Trigger::Hover, delay);
    }
}

fn schedule(page: &Rc<PageDom>, invoker: NodeId, show: bool, trigger: Trigger, delay: Duration) {
    let target = show.then(|| invoker_target(&page.dom.borrow(), invoker)).flatten();
    let token = {
        let mut st = page.interest.borrow_mut();
        st.seq += 1;
        let token = st.seq;
        st.pending.push(Pending { invoker, target, show, trigger, token });
        token
    };
    let weak = Rc::downgrade(page);
    page.post_delayed_task(
        delay,
        Box::new(move || {
            if let Some(page) = weak.upgrade() {
                if !page.is_disposed() {
                    run_pending(&page, token);
                }
            }
        }),
    );
}

/// A delay elapsed: the gain still holds when the pointer or focus is still there, the loss when
/// nothing keeps the interest by now.
fn run_pending(page: &Rc<PageDom>, token: u64) {
    let pending = {
        let mut st = page.interest.borrow_mut();
        let at = st.pending.iter().position(|p| p.token == token);
        let removed = at.map(|i| st.pending.remove(i));
        removed
    };
    let Some(p) = pending else { return };
    prune(page);
    if p.show {
        let (inside, same_target) = {
            let dom = page.dom.borrow();
            let from = match p.trigger {
                Trigger::Hover => page.hovered(),
                Trigger::Focus => dom.focused(page.document()).ok().flatten(),
            };
            let inside = from.is_some_and(|f| flat_chain(&dom, f).contains(&p.invoker));
            let same_target = p.target.is_some() && invoker_target(&dom, p.invoker) == p.target;
            (inside, same_target)
        };
        if inside && same_target {
            show(page, p.invoker, p.trigger);
        }
    } else {
        let lost = page.interest.borrow().active.iter().any(|a| a.invoker == p.invoker && !a.hover && !a.focus);
        if lost {
            lose(page, p.invoker, false);
        }
    }
}

/// What now keeps interest for `trigger` (the hovered or the focused element `from`) changed:
/// invokers it no longer reaches lose that part of their interest (and the interest, after the
/// end delay, with no part left); those it reaches again keep it.
fn reevaluate(page: &Rc<PageDom>, trigger: Trigger, from: Option<NodeId>) {
    {
        let st = page.interest.borrow();
        if st.active.is_empty() && st.pending.is_empty() {
            return;
        }
    }
    let (chain, kept) = {
        let dom = page.dom.borrow();
        let st = page.interest.borrow();
        let chain: FxHashSet<NodeId> = from.map(|f| flat_chain(&dom, f)).unwrap_or_default().into_iter().collect();
        (chain, kept_by(&dom, &st.active, from))
    };
    let mut lost: Vec<NodeId> = Vec::new();
    {
        let mut st = page.interest.borrow_mut();
        // A gain waiting for the delay is dropped when the pointer or focus left before it ran.
        st.pending.retain(|p| !(p.show && p.trigger == trigger && !chain.contains(&p.invoker)));
        let mut regained: Vec<NodeId> = Vec::new();
        for a in st.active.iter_mut() {
            let now = kept.contains(&a.invoker);
            let flag = match trigger {
                Trigger::Hover => &mut a.hover,
                Trigger::Focus => &mut a.focus,
            };
            let was = std::mem::replace(flag, now);
            if now && !was {
                regained.push(a.invoker);
            }
            if !now && was && !a.hover && !a.focus {
                lost.push(a.invoker);
            }
        }
        st.pending.retain(|p| p.show || !regained.contains(&p.invoker));
    }
    for invoker in lost {
        schedule_loss(page, invoker);
    }
}

// ----- entry points ------------------------------------------------------------

/// The pointer is now over `now` (`None`: it left the document) and entered `entered`
/// (innermost first, as `dispatch_boundary_events` computes them).
pub(crate) fn hover_changed(page: &Rc<PageDom>, entered: &[NodeId], now: Option<NodeId>) {
    prune(page);
    reevaluate(page, Trigger::Hover, now);
    let gains: Vec<NodeId> = {
        let dom = page.dom.borrow();
        entered
            .iter()
            .rev()
            .copied()
            .filter(|&n| is_candidate_invoker(&dom, n) && menubar_allows_implicit_hover(&dom, n) && invoker_target(&dom, n).is_some())
            .collect()
    };
    for invoker in gains {
        gain(page, invoker, Trigger::Hover);
    }
}

/// Focus moved from `prev` to `now` (`None`: nothing is focused). Only keyboard and script focus
/// gain interest; a pointer press that focuses an invoker is a click, not interest.
pub(crate) fn focus_changed(page: &Rc<PageDom>, prev: Option<NodeId>, now: Option<NodeId>) {
    prune(page);
    let mut gains: Vec<NodeId> = Vec::new();
    {
        let dom = page.dom.borrow();
        let now_chain = now.map(|n| flat_chain(&dom, n)).unwrap_or_default();
        {
            let mut st = page.interest.borrow_mut();
            // Focus leaving an invoker for another element ends its suppression (a blur to
            // nothing does not: the popover hiding moves focus back to the invoker next).
            if now.is_some() && !st.suppressed.is_empty() {
                st.suppressed.retain(|s| now_chain.contains(s));
            }
        }
        if !page.interest.borrow().pointer_focus {
            let candidates: Vec<NodeId> = now_chain.iter().copied().filter(|&n| is_candidate_invoker(&dom, n)).collect();
            if !candidates.is_empty() {
                let prev_chain = prev.map(|p| flat_chain(&dom, p)).unwrap_or_default();
                gains = candidates
                    .into_iter()
                    .filter(|n| !prev_chain.contains(n) && invoker_target(&dom, *n).is_some())
                    .collect();
            }
        }
    }
    reevaluate(page, Trigger::Focus, now);
    for invoker in gains.into_iter().rev() {
        gain(page, invoker, Trigger::Focus);
    }
}

/// The popover `el` is about to hide (its closing steps, before its state changes): the invokers
/// that have interest in it lose it at once. `loseinterest` fires first when the hide fires
/// events (a listener canceling it keeps the interest), not when an attribute change hides the
/// popover silently or the invoker is no longer one (disabled).
pub(crate) fn popover_hiding(page: &Rc<PageDom>, el: NodeId, fire_events: bool) {
    if page.interest.try_borrow().map_or(true, |st| st.active.is_empty()) {
        return;
    }
    let invokers: Vec<(NodeId, bool)> =
        page.interest.borrow().active.iter().filter(|a| a.target == el).map(|a| (a.invoker, a.focus)).collect();
    for (invoker, focus) in invokers {
        let valid = invoker_target(&page.dom.borrow(), invoker) == Some(el);
        if fire_events && valid && !fire_interest(page, "loseinterest", el, invoker) {
            continue;
        }
        {
            let mut st = page.interest.borrow_mut();
            st.active.retain(|a| a.invoker != invoker);
            st.pending.retain(|p| p.invoker != invoker);
            if focus && !st.suppressed.contains(&invoker) {
                st.suppressed.push(invoker);
            }
        }
        let _ = page.dom.borrow_mut().set_interest(invoker, None);
    }
}

/// The lose interest hotkey (Escape): every invoker with interest loses it now, without its end
/// delay, and the target popovers the interest opened close with focus returning as for any
/// close request. True when it took the key.
pub(crate) fn lose_interest_hotkey(page: &Rc<PageDom>) -> bool {
    let invokers: Vec<NodeId> = {
        let mut st = page.interest.borrow_mut();
        // A gain still waiting for its delay is canceled too.
        st.pending.retain(|p| !p.show);
        if st.active.is_empty() {
            return false;
        }
        let focused: Vec<NodeId> = st.active.iter().filter(|a| a.focus).map(|a| a.invoker).collect();
        for f in focused {
            if !st.suppressed.contains(&f) {
                st.suppressed.push(f);
            }
        }
        let all: Vec<NodeId> = st.active.iter().map(|a| a.invoker).collect();
        all
    };
    for invoker in invokers.into_iter().rev() {
        lose_with(page, invoker, true, false);
    }
    true
}
